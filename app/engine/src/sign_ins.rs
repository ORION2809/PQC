//! Somebody who knows the password can sign in, on a device that nobody approves. They read no message, but
//! they see who writes with whom and when. So the user hears of each of them.

use std::collections::{BTreeMap, BTreeSet};

use matrix_sdk::{Client, ruma::OwnedDeviceId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, clock, trust::own_other_devices};

const KEY: &[u8] = b"nacre.sign_ins";
/// Whoever signs in on their own new device approves it meanwhile, and there's nothing to ask.
const LATER: u64 = 10 * 60 * 1000;
/// Nobody signs in that often.
const MOST: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Seen {
    /// The user knows these, or was asked about them as approved devices.
    known: BTreeSet<OwnedDeviceId>,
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
}

impl Seen {
    /// What was there when this device began to look stands in the list of devices.
    fn first(there: &BTreeMap<OwnedDeviceId, Option<String>>) -> Self {
        Self {
            known: there.keys().cloned().collect(),
            unclear: BTreeMap::new(),
        }
    }

    fn look(
        &mut self,
        there: &BTreeMap<OwnedDeviceId, Option<String>>,
        approved: &BTreeSet<OwnedDeviceId>,
        now: u64,
    ) {
        // One that signs out and comes back is news again.
        self.known
            .retain(|id| there.contains_key(id) || approved.contains(id));
        // About an approved one the user is asked another way, see `devices`.
        self.known.extend(approved.iter().cloned());
        self.unclear.retain(|id, _| !approved.contains(id));
        for (id, one) in &mut self.unclear {
            one.gone = !there.contains_key(id);
        }
        for (id, name) in there {
            if !self.known.contains(id)
                && !self.unclear.contains_key(id)
                && self.unclear.len() < MOST
            {
                let (name, gone) = (name.clone(), false);
                self.unclear.insert(
                    id.clone(),
                    One {
                        at: now,
                        name,
                        gone,
                    },
                );
            }
        }
    }

    fn to_ask_about(&self, now: u64) -> impl Iterator<Item = (&OwnedDeviceId, &One)> {
        // The clock can have been set back.
        let waited = move |at: u64| now < at || now - at >= LATER;
        self.unclear.iter().filter(move |(_, one)| waited(one.at))
    }

    fn are_known(&mut self, ids: &BTreeSet<OwnedDeviceId>) {
        for id in ids {
            if self.unclear.remove(id).is_some() {
                self.known.insert(id.clone());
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
    let seen = load(client).await?.unwrap_or_default();
    Ok(seen
        .to_ask_about(clock::heard_at())
        .map(|(id, one)| json!({ "id": id, "name": one.name, "at": one.at, "gone": one.gone }))
        .collect())
}

pub(crate) async fn are_known(active: &Active, ids: &BTreeSet<OwnedDeviceId>) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let mut seen = load(&active.client).await?.unwrap_or_default();
    seen.are_known(ids);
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
        let there = there
            .map(|one| (one.device_id, name(one.display_name)))
            .collect();
        let approved = own_other_devices(client).await?;
        let approved = approved
            .iter()
            .map(|device| device.device_id().to_owned())
            .collect();
        let now = clock::heard_at();
        {
            let _turn = active.own_devices.lock().await;
            let before = load(client).await?;
            let mut seen = before.clone().unwrap_or_else(|| Seen::first(&there));
            seen.look(&there, &approved, now);
            if before.as_ref() != Some(&seen) {
                save(client, &seen).await?;
            }
            if seen.to_ask_about(now).next().is_none() {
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

    fn all<const N: usize>(ids: [&str; N]) -> BTreeMap<OwnedDeviceId, Option<String>> {
        ids.map(|id| (id.into(), Some(format!("{id}'s name"))))
            .into()
    }

    fn ids<const N: usize>(ids: [&str; N]) -> BTreeSet<OwnedDeviceId> {
        ids.map(Into::into).into()
    }

    fn asked(seen: &Seen, now: u64) -> Vec<(&str, bool)> {
        seen.to_ask_about(now)
            .map(|(id, one)| (id.as_str(), one.gone))
            .collect()
    }

    #[test]
    fn the_user_hears_of_a_sign_in_that_nobody_approved() {
        let mut seen = Seen::first(&all(["PHONE", "OLD"]));
        seen.look(&all(["PHONE", "OLD"]), &ids(["PHONE"]), 0);
        assert!(asked(&seen, LATER * 9).is_empty());

        // The user's own new one is approved within minutes, the other isn't.
        seen.look(
            &all(["PHONE", "OLD", "TABLET", "THIEF"]),
            &ids(["PHONE"]),
            1_000,
        );
        assert!(asked(&seen, LATER).is_empty());
        let there = all(["PHONE", "OLD", "TABLET", "THIEF"]);
        seen.look(&there, &ids(["PHONE", "TABLET"]), 60_000);
        assert_eq!(asked(&seen, LATER + 1_000), [("THIEF", false)]);

        // Whoever has looked around signs out again, and was there all the same.
        seen.look(
            &all(["PHONE", "OLD", "TABLET"]),
            &ids(["PHONE", "TABLET"]),
            90_000,
        );
        assert_eq!(asked(&seen, LATER + 1_000), [("THIEF", true)]);
        seen.are_known(&ids(["THIEF", "NOBODY"]));
        assert!(asked(&seen, LATER * 9).is_empty());
        assert!(
            !seen
                .known
                .contains(<&matrix_sdk::ruma::DeviceId>::from("NOBODY"))
        );

        // The next time is another one.
        seen.look(&there, &ids(["PHONE", "TABLET"]), LATER * 9);
        seen.look(&there, &ids(["PHONE", "TABLET"]), LATER * 9);
        assert_eq!(asked(&seen, LATER * 10), [("THIEF", false)]);
        // With a clock that was set back, rather at once.
        assert_eq!(asked(&seen, 0), [("THIEF", false)]);
    }
}
