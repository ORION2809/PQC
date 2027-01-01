//! Somebody who knows the password can sign in, on a device that nobody approves. They read no message, but
//! they see who writes with whom and when. So the user hears of each of them.

use std::collections::{BTreeMap, BTreeSet};

use matrix_sdk::{Client, ruma::OwnedDeviceId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, clock, trust::own_other_devices};

const KEY: &[u8] = b"nacre.sign_ins";
const SIGN_INS: &str = "io.github.orion2809.sign_ins";
/// Whoever signs in on their own new device approves it meanwhile, and there's nothing to ask.
const LATER: u64 = 10 * 60 * 1000;
/// Nobody signs in that often. Those that are there still, those that are gone, and those of them that could read
/// along have so many places each: whoever knows only the password could fill them before the one that matters.
const MOST: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Seen {
    /// The user knows these, or was asked about them as approved devices. And when they signed in, as far as the
    /// server says.
    known: BTreeMap<OwnedDeviceId, u64>,
    /// Since when the others are there, and what the server calls them.
    unclear: BTreeMap<OwnedDeviceId, One>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct One {
    at: u64,
    name: Option<String>,
    /// It signed out again. It still was there.
    #[serde(default)]
    gone: bool,
    /// It was approved, as far as the server says, and nobody else says so any more.
    #[serde(default)]
    read: bool,
    /// The user said that it wasn't them. They're asked again only as long as it's there.
    #[serde(default)]
    denied: bool,
}

/// What the server lists, with the names, and when somebody signed in, also if they're gone again.
#[derive(Default)]
struct There {
    listed: BTreeMap<OwnedDeviceId, Option<String>>,
    signed_in: BTreeMap<OwnedDeviceId, u64>,
    /// Those of the ones that are gone that the user's identity had approved.
    approved: BTreeSet<OwnedDeviceId>,
}

impl There {
    fn all(&self) -> BTreeMap<OwnedDeviceId, u64> {
        let listed = self.listed.keys().map(|id| (id.clone(), 0));
        let signed_in = self.signed_in.iter().map(|(id, at)| (id.clone(), *at));
        // The later ones win.
        listed.chain(signed_in).collect()
    }
}

impl Seen {
    /// What was there when this device began to look stands in the list of devices.
    fn first(there: &There) -> Self {
        Self {
            known: there.all(),
            unclear: BTreeMap::new(),
        }
    }

    /// In `out` is when the user removed which devices, here or on another one of theirs.
    fn look(
        &mut self,
        there: &There,
        approved: &BTreeSet<OwnedDeviceId>,
        out: &BTreeMap<String, u64>,
        now: u64,
    ) {
        let all = there.all();
        // They know of that one, or they couldn't have removed it. Not if it's there again, or still.
        for (id, signed_in) in &all {
            let is_out = out.get(id.as_str()).is_some_and(|at| at > signed_in);
            if is_out && !there.listed.contains_key(id) {
                self.unclear.remove(id);
                self.known.insert(id.clone(), *signed_in);
            }
        }
        // One that signs out and comes back is news again.
        self.known
            .retain(|id, _| all.contains_key(id) || approved.contains(id));
        // About an approved one the user is asked another way, see `devices`.
        for id in approved {
            let at = all.get(id).copied().unwrap_or(0);
            self.known.insert(id.clone(), at);
        }
        self.unclear.retain(|id, one| {
            one.gone = !there.listed.contains_key(id);
            one.read = one.gone && there.approved.contains(id);
            let is_over = one.gone && one.denied;
            if is_over {
                self.known
                    .insert(id.clone(), all.get(id).copied().unwrap_or(0));
            }
            !approved.contains(id) && !is_over
        });
        for (id, signed_in) in all {
            let is_known = self.known.get(&id).is_some_and(|at| signed_in <= *at);
            let listed = there.listed.get(&id);
            let read = listed.is_none() && there.approved.contains(&id);
            let alike = |one: &&One| (one.gone, one.read) == (listed.is_none(), read);
            let is_full = || self.unclear.values().filter(alike).count() >= MOST;
            if is_known || self.unclear.contains_key(&id) || is_full() {
                continue;
            }
            self.known.remove(&id);
            let one = One {
                at: if signed_in == 0 { now } else { signed_in },
                name: listed.cloned().flatten(),
                gone: listed.is_none(),
                read,
                denied: false,
            };
            self.unclear.insert(id, one);
        }
        // Those that were there sign out one after the other.
        for read in [false, true] {
            let alike = |one: &One| one.gone && one.read == read;
            let all = self.unclear.iter().filter(|(_, one)| alike(one));
            let mut all: Vec<_> = all.map(|(id, one)| (one.at, id.clone())).collect();
            all.sort_unstable();
            for (at, id) in all.into_iter().skip(MOST) {
                self.unclear.remove(&id);
                self.known.insert(id, at);
            }
        }
    }

    fn to_ask_about(&self, now: u64) -> impl Iterator<Item = (&OwnedDeviceId, &One)> {
        // The clock can have been set back.
        let waited = move |at: u64| now < at || now - at >= LATER;
        self.unclear.iter().filter(move |(_, one)| waited(one.at))
    }

    fn answer(&mut self, ids: &BTreeSet<OwnedDeviceId>, mine: bool) {
        for id in ids {
            if let Some(one) = self.unclear.get_mut(id).filter(|one| !mine && !one.gone) {
                one.denied = true;
            } else if let Some(one) = self.unclear.remove(id) {
                self.known.insert(id.clone(), one.at);
            }
        }
    }
}

async fn load(client: &Client) -> Result<Option<Seen>> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    Ok(saved
        .map(|saved| serde_json::from_slice(&saved))
        .transpose()?)
}

async fn save(client: &Client, seen: &Seen) -> Result<()> {
    let seen = serde_json::to_vec(seen)?;
    client.state_store().set_custom_value(KEY, seen).await?;
    Ok(())
}

pub(crate) async fn to_ask_about(client: &Client) -> Result<Vec<Value>> {
    let mut seen = load(client).await?.unwrap_or_default();
    if !seen.unclear.is_empty() {
        // It can have been approved a moment ago.
        for device in own_other_devices(client).await? {
            seen.unclear.remove(device.device_id());
        }
    }
    Ok(seen
        .to_ask_about(clock::heard_at())
        .map(|(id, one)| json!({ "id": id, "name": one.name, "at": one.at, "gone": one.gone, "read": one.read }))
        .collect())
}

/// Whether the user was asked about one, as far as anybody knew at the last look. It can have been approved since.
pub(crate) async fn was_asking(client: &Client) -> bool {
    let seen = load(client).await.ok().flatten().unwrap_or_default();
    seen.to_ask_about(clock::heard_at()).next().is_some()
}

/// By the server module, see `note_sign_in` in nacre_events.py. Another server doesn't say it.
async fn signed_in(
    client: &Client,
) -> Result<(BTreeMap<OwnedDeviceId, u64>, BTreeSet<OwnedDeviceId>)> {
    let Some(said) = client.account().account_data_raw(SIGN_INS.into()).await? else {
        return Ok(Default::default());
    };
    let said: Value = said.deserialize_as_unchecked().unwrap_or_default();
    let all = said["all"].as_object().cloned().unwrap_or_default();
    let all = all
        .into_iter()
        .filter_map(|(id, at)| Some((id.into(), at.as_u64()?)));
    let approved = said["approved"].as_array().cloned().unwrap_or_default();
    let approved = approved.iter().filter_map(Value::as_str).map(Into::into);
    // The server keeps so many of both kinds.
    let most = 2 * MOST;
    Ok((all.take(most).collect(), approved.take(most).collect()))
}

pub(crate) async fn answer(
    active: &Active,
    ids: &BTreeSet<OwnedDeviceId>,
    mine: bool,
) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let mut seen = load(&active.client).await?.unwrap_or_default();
    seen.answer(ids, mine);
    save(&active.client, &seen).await
}

impl Engine {
    /// Now and then. The server tells nobody of a device that has no keys.
    pub(crate) async fn look_who_signed_in(&self, active: &Active) {
        if let Err(error) = self.look_who_signed_in_now(active).await {
            tracing::info!("It isn't known who else is signed in: {error}");
        }
    }

    async fn look_who_signed_in_now(&self, active: &Active) -> Result<()> {
        let client = &active.client;
        // A device that isn't approved itself has nobody to warn.
        let own = client.encryption().get_own_device().await?;
        if !own.is_some_and(|own| own.is_cross_signed_by_owner()) {
            return Ok(());
        }
        let listed = crate::error::soon(client.devices()).await?.devices;
        let there = listed
            .into_iter()
            .filter(|one| Some(&*one.device_id) != client.device_id());
        let name = |name: Option<String>| name.as_deref().map(crate::trust::tidy);
        let (mut signed_in, were_approved) = signed_in(client).await?;
        signed_in.retain(|id, _| Some(&**id) != client.device_id());
        let there = There {
            listed: there
                .map(|one| (one.device_id, name(one.display_name)))
                .collect(),
            signed_in,
            approved: were_approved,
        };
        let approved = own_other_devices(client).await?;
        let approved = approved
            .iter()
            .map(|device| device.device_id().to_owned())
            .collect();
        let out = crate::devices::out_there(client).await?;
        let now = clock::heard_at();
        {
            let _turn = active.own_devices.lock().await;
            let before = load(client).await?;
            let asked = before
                .as_ref()
                .is_some_and(|before| before.to_ask_about(now).next().is_some());
            let mut seen = before.clone().unwrap_or_else(|| Seen::first(&there));
            seen.look(&there, &approved, &out, now);
            if before.as_ref() != Some(&seen) {
                save(client, &seen).await?;
            }
            // Also once there is nothing to ask any more: the question may stand on the screen.
            if !asked && seen.to_ask_about(now).next().is_none() {
                return Ok(());
            }
        }
        self.emit("app.state", self.state().await?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there<const N: usize>(ids: [&str; N]) -> There {
        There {
            listed: ids.map(|id| (id.into(), Some(id.to_owned()))).into(),
            signed_in: BTreeMap::new(),
            approved: BTreeSet::new(),
        }
    }

    fn ids<const N: usize>(ids: [&str; N]) -> BTreeSet<OwnedDeviceId> {
        ids.map(Into::into).into()
    }

    fn asked(seen: &Seen, now: u64) -> Vec<(&str, bool)> {
        seen.to_ask_about(now)
            .map(|(id, one)| (id.as_str(), one.gone))
            .collect()
    }

    /// Whoever knows the password signs in and out as often as they like.
    #[test]
    fn many_sign_ins_hide_none_that_matters_more() {
        let mut seen = Seen::first(&there(["PHONE"]));
        let gone = |n: u64| (format!("GONE{n}").into(), 1_000 + n);
        let mut now = there(["PHONE"]);
        now.signed_in = (0..100).map(gone).collect();
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 2_000);
        assert_eq!(asked(&seen, LATER * 2).len(), MOST);
        now.listed.insert("THERE".into(), None);
        now.signed_in.insert("READ".into(), 1_500);
        now.approved.insert("READ".into());
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 2_000);
        let all = asked(&seen, LATER * 2);
        assert_eq!(all.len(), MOST + 2);
        assert!(all.contains(&("THERE", false)) && all.contains(&("READ", true)));

        // Fifty that are there go at once, and the list doesn't grow with each such time.
        now.listed.clear();
        now.signed_in.insert("THERE".into(), 1);
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 2_000);
        let all = asked(&seen, LATER * 2);
        assert_eq!(all.len(), MOST + 1);
        assert!(all.contains(&("READ", true)));
    }

    #[test]
    fn the_user_hears_of_a_sign_in_that_nobody_approved() {
        let old = there(["PHONE", "OLD"]);
        let mut seen = Seen::first(&old);
        seen.look(&old, &ids(["PHONE"]), &BTreeMap::new(), 0);
        assert!(asked(&seen, LATER * 9).is_empty());

        // The user's own new one is approved within minutes, the other isn't.
        let now = there(["PHONE", "OLD", "TABLET", "THIEF"]);
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 1_000);
        assert!(asked(&seen, LATER).is_empty());
        seen.look(&now, &ids(["PHONE", "TABLET"]), &BTreeMap::new(), 60_000);
        assert_eq!(asked(&seen, LATER + 1_000), [("THIEF", false)]);

        // With a clock that was set back, rather at once.
        assert_eq!(asked(&seen, 0), [("THIEF", false)]);

        // Whoever has looked around signs out again, and was there all the same.
        let without = there(["PHONE", "OLD", "TABLET"]);
        seen.look(
            &without,
            &ids(["PHONE", "TABLET"]),
            &BTreeMap::new(),
            90_000,
        );
        assert_eq!(asked(&seen, LATER + 1_000), [("THIEF", true)]);
        seen.answer(&ids(["THIEF", "NOBODY"]), true);
        assert!(asked(&seen, LATER * 9).is_empty());

        // The next time is another one.
        seen.look(
            &without,
            &ids(["PHONE", "TABLET"]),
            &BTreeMap::new(),
            LATER * 9,
        );
        seen.look(&now, &ids(["PHONE", "TABLET"]), &BTreeMap::new(), LATER * 9);
        assert_eq!(asked(&seen, LATER * 10), [("THIEF", false)]);
        // It wasn't the user, and once it's removed there's nothing more to ask.
        seen.answer(&ids(["THIEF"]), false);
        assert_eq!(asked(&seen, LATER * 10), [("THIEF", false)]);
        seen.look(
            &without,
            &ids(["PHONE", "TABLET"]),
            &BTreeMap::new(),
            LATER * 11,
        );
        assert!(asked(&seen, LATER * 20).is_empty());
    }

    /// The user removed it on their phone. This one asks nothing about it any more, unless it comes back after that.
    #[test]
    fn whoever_was_removed_on_another_device_is_known() {
        let mut now = there(["PHONE", "THIEF"]);
        now.signed_in = [("THIEF".into(), 20)].into();
        let mut seen = Seen::first(&there(["PHONE"]));
        let look = |seen: &mut Seen, now: &There, out: &[(&str, u64)]| {
            let out = out.iter().map(|(id, at)| ((*id).to_owned(), *at)).collect();
            seen.look(now, &ids(["PHONE"]), &out, 30);
        };
        look(&mut seen, &now, &[("THIEF", 40)]);
        assert_eq!(
            asked(&seen, LATER * 9),
            [("THIEF", false)],
            "it's still there"
        );
        now.listed
            .remove(<&matrix_sdk::ruma::DeviceId>::from("THIEF"));
        look(&mut seen, &now, &[("THIEF", 10)]);
        assert_eq!(asked(&seen, LATER * 9), [("THIEF", true)]);
        look(&mut seen, &now, &[("THIEF", 40)]);
        assert!(asked(&seen, LATER * 9).is_empty());
        now.signed_in.insert("THIEF".into(), 50);
        look(&mut seen, &now, &[("THIEF", 40)]);
        assert_eq!(asked(&seen, LATER * 9), [("THIEF", true)]);
    }

    /// No app was online meanwhile, but the server wrote it down.
    #[test]
    fn whoever_only_looked_around_was_there() {
        let mut now = there(["PHONE"]);
        now.signed_in = [("PHONE".into(), 5), ("BEFORE".into(), 5)].into();
        let mut seen = Seen::first(&now);
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 10);
        assert!(asked(&seen, LATER * 9).is_empty());
        now.signed_in.insert("THIEF".into(), 20);
        for _ in 0..2 {
            seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 30);
            assert_eq!(asked(&seen, LATER * 9), [("THIEF", true)]);
        }
        seen.answer(&ids(["THIEF"]), true);
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 40);
        assert!(asked(&seen, LATER * 9).is_empty());
        // And once more.
        now.signed_in.insert("THIEF".into(), 50);
        seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 60);
        assert_eq!(asked(&seen, LATER * 9), [("THIEF", true)]);
        // One with the recovery key was approved, while this device was away.
        assert!(!seen.unclear[<&matrix_sdk::ruma::DeviceId>::from("THIEF")].read);
        now.signed_in.insert("READER".into(), 70);
        now.approved = ids(["READER"]);
        for _ in 0..2 {
            seen.look(&now, &ids(["PHONE"]), &BTreeMap::new(), 80);
            let read = seen.unclear.iter().filter(|(_, one)| one.read);
            assert_eq!(
                read.map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
                ["READER"]
            );
        }
    }
}
