//! Tells the user when a device was added to their account. Whoever has the password and the recovery
//! key, or an open phone for a minute, can approve a device of their own, and then reads everything
//! without a sign of it.

use std::{collections::BTreeMap, pin::pin, sync::Arc, time::Duration};

use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    encryption::identities::Device,
    ruma::{DeviceKeyAlgorithm, OwnedDeviceId},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Active, Engine, Result,
    disappearing::{internal, now},
    trust::own_other_devices,
};

const KNOWN: &[u8] = b"nacre.own_devices";
/// Whoever holds this device right now may be the one who approved the other. So the question comes
/// when they are likely to have given it back.
const LATER: u64 = 60 * 60 * 1000;
/// When a new device couldn't be reached.
const TELL_AGAIN: Duration = Duration::from_secs(20);
/// Those that were removed, here or on another device of this user, and when.
const REMOVED: &[u8] = b"nacre.own_devices.removed";

/// The approved devices that were seen so far. Those the user doesn't know about yet have the time
/// when they were first seen here.
#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
struct Known(BTreeMap<String, Option<u64>>);

impl Known {
    /// What was there when this device began to look is no news.
    fn look(known: Option<Self>, approved: Vec<String>, now: u64) -> Self {
        let Some(Self(mut all)) = known else {
            return Self(approved.into_iter().map(|one| (one, None)).collect());
        };
        for one in approved {
            all.entry(one).or_insert(Some(now));
        }
        for since in all.values_mut().flatten() {
            // The clock was set back.
            *since = now.min(*since);
        }
        Self(all)
    }

    /// The server says that these don't exist any more. One that comes back is news again: it was
    /// signed out, or the server hid it just while the user looked at the list.
    fn gone(&mut self, devices: &[String]) {
        self.0
            .retain(|one, since| since.is_some() || !devices.contains(one));
    }

    /// Whoever sees one of these from now on is asked whether they know it.
    fn ask_about(&mut self, ids: &[OwnedDeviceId], now: u64) {
        for (one, since) in &mut self.0 {
            let id = one.split(' ').next().unwrap_or_default();
            if ids.iter().any(|gone| gone == id) {
                *since = Some(now);
            }
        }
    }

    fn added(&self, device: &str) -> Option<u64> {
        self.0.get(device).copied().flatten()
    }
}

/// Someone can sign in with the name of a device that is gone. Its key is another one.
pub(crate) fn mark(device: &Device) -> String {
    let key = device.get_key(DeviceKeyAlgorithm::Ed25519);
    let key = key.map(|key| key.to_base64()).unwrap_or_default();
    format!("{} {key}", device.device_id())
}

async fn saved(client: &Client) -> Result<Option<Known>> {
    let saved = client.state_store().get_custom_value(KNOWN).await?;
    Ok(saved.and_then(|saved| serde_json::from_slice(&saved).ok()))
}

/// When an approved device was first seen here, if the user hasn't said that they know it.
pub(crate) async fn added(client: &Client) -> Result<impl Fn(&Device) -> Option<u64> + use<>> {
    let known = saved(client).await?.unwrap_or_default();
    Ok(move |device: &Device| known.added(&mark(device)))
}

/// How long the question about a new device waits. Not at all once another one was removed: whoever has
/// that one still has the keys to approve a third, and they'd get everything until somebody asks. The
/// removed one itself can still be on the server's list for a moment.
async fn later(client: &Client) -> Result<impl Fn(&Device) -> u64 + use<>> {
    let removed = removed(client).await?;
    Ok(move |device: &Device| {
        if removed.is_empty() || removed.contains_key(device.device_id()) {
            LATER
        } else {
            0
        }
    })
}

/// The devices to ask the user about.
pub(crate) async fn to_ask_about(client: &Client) -> Result<Vec<Value>> {
    let added = added(client).await?;
    let later = later(client).await?;
    let mut all = Vec::new();
    for device in own_other_devices(client).await? {
        if let Some(at) = added(&device).filter(|at| at + later(&device) <= now()) {
            let name = device.display_name().map(crate::trust::tidy);
            all.push(json!({ "id": device.device_id(), "name": name, "at": at }));
        }
    }
    Ok(all)
}

/// The user said that these are theirs. If one of them was removed, it's one of them again.
pub(crate) async fn are_known(active: &Active, ids: &[OwnedDeviceId]) -> Result<()> {
    let turn = active.own_devices.lock().await;
    let client = &active.client;
    let mut known = saved(client).await?.unwrap_or_default();
    for device in own_other_devices(client).await? {
        if ids.iter().any(|id| id == device.device_id()) {
            known.0.insert(mark(&device), None);
        }
    }
    save(client, &known).await?;
    let let_in = client.encryption().let_back_in(ids).await;
    let_in.map_err(internal)?;
    drop(turn);
    // They hear now what this device knows.
    look(active).await?;
    Ok(())
}

/// Takes note that these aren't there any more, neither in the list nor among the keys.
pub(crate) async fn are_gone(active: &Active, devices: &[Device]) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let mut known = saved(&active.client).await?.unwrap_or_default();
    known.gone(&devices.iter().map(mark).collect::<Vec<_>>());
    save(&active.client, &known).await
}

/// Removes devices from the account with `remove`. From then on they get nothing from here, whatever
/// the server says about them: the news of it takes a moment, and the server could keep it back. It
/// could also hide one just while it's removed, so they count by name.
///
/// The user's other devices hear it from this one, because they have only the server's list otherwise.
/// And if the server still shows it later on, the user is asked about it.
pub(crate) async fn remove(
    active: &Active,
    ids: &[OwnedDeviceId],
    remove: impl Future<Output = Result<()>>,
) -> Result<()> {
    remove.await?;
    let turn = active.own_devices.lock().await;
    let at = now();
    shut_out(active, &ids.iter().map(|id| (id.clone(), at)).collect()).await?;
    drop(turn);
    let client = active.client.clone();
    active.spawn(async move {
        if let Err(error) = crate::own::tell_who_is_out(&client).await {
            tracing::warn!("The other devices hear later that one was removed: {error}");
        }
    });
    Ok(())
}

type Removed = BTreeMap<OwnedDeviceId, u64>;

async fn removed(client: &Client) -> Result<Removed> {
    let saved = client.state_store().get_custom_value(REMOVED).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

async fn shut_out(active: &Active, new: &Removed) -> Result<()> {
    let client = &active.client;
    let ids: Vec<_> = new.keys().cloned().collect();
    client.encryption().keep_out(&ids).await.map_err(internal)?;
    let mut known = saved(client).await?.unwrap_or_default();
    known.ask_about(&ids, now());
    save(client, &known).await?;
    let mut all = removed(client).await?;
    all.extend(new.clone());
    let all = serde_json::to_vec(&all)?;
    client.state_store().set_custom_value(REMOVED, all).await?;
    Ok(())
}

/// The devices that get nothing from here, and since when.
pub(crate) async fn who_is_out(client: &Client) -> Result<Removed> {
    let ids = client.encryption().who_is_kept_out().await;
    let since = removed(client).await?;
    let ids = ids.map_err(internal)?.into_iter();
    // Those without a time are from before it was noted.
    Ok(ids
        .map(|id| {
            let at = since.get(&id).copied().unwrap_or(1);
            (id, at)
        })
        .collect())
}

/// Another device of this user removed these. It says so again whenever it starts, and that counts
/// once: the user can have said since that one is theirs.
pub(crate) async fn are_out(active: &Active, mut all: Removed) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let known = removed(&active.client).await?;
    all.retain(|id, at| {
        Some(&**id) != active.client.device_id() && known.get(id).is_none_or(|known| known < at)
    });
    if all.is_empty() {
        return Ok(());
    }
    shut_out(active, &all).await
}

/// The names of the approved devices that were ever seen here and not signed out since.
pub(crate) async fn seen(client: &Client) -> Result<Vec<OwnedDeviceId>> {
    let known = saved(client).await?.unwrap_or_default();
    let names = known.0.keys().filter_map(|mark| mark.split(' ').next());
    Ok(names.map(Into::into).collect())
}

async fn save(client: &Client, known: &Known) -> Result<()> {
    let value = serde_json::to_vec(known).expect("valid JSON");
    client.state_store().set_custom_value(KNOWN, value).await?;
    Ok(())
}

/// Remembers which approved devices there are. Returns how long it is until there's something to ask.
async fn look(active: &Active) -> Result<Option<Duration>> {
    let _turn = active.own_devices.lock().await;
    let client = &active.client;
    let own = client.encryption().get_own_device().await?;
    // Until this device is approved, it can't tell which of the others are.
    if !own.is_some_and(|device| device.is_cross_signed_by_owner()) {
        return Ok(None);
    }
    let devices = own_other_devices(client).await?;
    let before = saved(client).await?;
    let first = before.is_none();
    let had = before.as_ref().map(|known| known.0.clone());
    let known = Known::look(before, devices.iter().map(mark).collect(), now());
    if first || had.as_ref() != Some(&known.0) {
        save(client, &known).await?;
    }
    // Where one was removed before, a new one hears nothing until the user knows it.
    let later = later(client).await?;
    let (unclear, clear): (Vec<_>, Vec<_>) = devices
        .iter()
        .partition(|device| later(device) == 0 && known.added(&mark(device)).is_some());
    let told = crate::own::tell_new_ones(client, &clear, &unclear).await;
    if let Err(error) = &told {
        tracing::warn!("A new device doesn't know yet what this one knows: {error}");
    }
    let given = crate::trust::give_backup_key(client, &clear).await;
    if let Err(error) = &given {
        tracing::warn!("A new device doesn't have the key of the backup yet: {error}");
    }
    let due = devices
        .iter()
        .filter_map(|device| Some(known.added(&mark(device))? + later(device)));
    let next = due.filter(|at| *at > now()).min();
    let next = next.map(|at| Duration::from_millis(at - now()));
    let again = (!matches!((&told, &given), (Ok(true), Ok(true)))).then_some(TELL_AGAIN);
    Ok(next.into_iter().chain(again).min())
}

impl Engine {
    pub(crate) fn watch_own_devices(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let encryption = active.client.encryption();
        let own = active.client.user_id().expect("signed in").to_owned();
        active.spawn(async move {
            let (Ok(devices), Ok(identities)) = (
                encryption.devices_stream().await,
                encryption.user_identities_stream().await,
            ) else {
                return;
            };
            let devices =
                devices.map(|now| now.new.contains_key(&own) || now.changed.contains_key(&own));
            let people =
                identities.map(|now| now.new.contains_key(&own) || now.changed.contains_key(&own));
            let mut changes = pin!(futures_util::stream::select(devices, people));
            if let Some(active) = account.upgrade()
                && let Err(error) = crate::own::tell_who_is_out(&active.client).await
            {
                tracing::warn!("The other devices don't hear again who was removed: {error}");
            }
            loop {
                let wait = {
                    let Some(active) = account.upgrade() else {
                        return;
                    };
                    look(&active).await.unwrap_or_else(|error| {
                        tracing::warn!("Couldn't look at the own devices: {error}");
                        None
                    })
                };
                let state = engine.state().await;
                if let Ok(state) = state
                    && state["new_devices"]
                        .as_array()
                        .is_some_and(|all| !all.is_empty())
                {
                    engine.emit("app.state", state);
                }
                // A computer that sleeps doesn't count the time, so it looks again now and then.
                let wait = wait.map_or(LATER, |wait| wait.as_millis() as u64 + 1000);
                let wait = Duration::from_millis(wait.min(10 * 60 * 1000));
                let mine = async {
                    while let Some(mine) = changes.next().await {
                        if mine {
                            return true;
                        }
                    }
                    false
                };
                if let Ok(false) = tokio::time::timeout(wait, mine).await {
                    return;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Known;

    #[test]
    fn a_device_is_news_until_the_user_knows_it() {
        let names = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
        let known = Known::look(None, names(&["phone"]), 1000);
        assert_eq!(known.added("phone"), None);
        let known = Known::look(Some(known), names(&["phone", "thief"]), 2000);
        assert_eq!(
            (known.added("phone"), known.added("thief")),
            (None, Some(2000))
        );
        // It stays, also when the server hides the device for a while.
        let known = Known::look(Some(known), names(&["phone"]), 3000);
        let mut known = Known::look(Some(known), names(&["phone", "thief"]), 4000);
        assert_eq!(known.added("thief"), Some(2000));
        // A clock that was set back doesn't put the question off for years.
        known = Known::look(Some(known), names(&["thief"]), 500);
        assert_eq!(known.added("thief"), Some(500));
        known.0.insert("thief".to_owned(), None);
        let known = Known::look(Some(known), names(&["phone", "thief"]), 5000);
        assert_eq!(known.added("thief"), None);
        // Signed out, and back again.
        let mut known = Known::look(Some(known), names(&["phone", "new"]), 6000);
        known.gone(&names(&["thief", "new"]));
        let known = Known::look(Some(known), names(&["phone", "thief", "new"]), 7000);
        let added = ["phone", "thief", "new"].map(|one| known.added(one));
        assert_eq!(added, [None, Some(7000), Some(6000)]);
        assert_eq!(Known::look(None, Vec::new(), 1).0.len(), 0);
        assert_eq!(
            Known::look(Some(Known::default()), names(&["new"]), 7).added("new"),
            Some(7)
        );
    }
}
