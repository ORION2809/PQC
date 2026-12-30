//! Tells the user when a device was added to their account. Whoever has the password and the recovery
//! key, or an open phone for a minute, can approve a device of their own, and then reads everything
//! without a sign of it.

use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    sync::Arc,
    time::Duration,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    encryption::{LocalTrust, identities::Device},
    ruma::{DeviceKeyAlgorithm, OwnedDeviceId},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, disappearing::now, trust::own_other_devices};

const KNOWN: &[u8] = b"nacre.own_devices";
const REMOVED: &[u8] = b"nacre.own_devices.removed";
/// Whoever holds this device right now may be the one who approved the other. So the question comes
/// when they are likely to have given it back.
const LATER: u64 = 60 * 60 * 1000;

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

    fn added(&self, device: &str) -> Option<u64> {
        self.0.get(device).copied().flatten()
    }
}

/// Someone can sign in with the name of a device that is gone. Its key is another one.
fn mark(device: &Device) -> String {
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

/// The devices to ask the user about.
pub(crate) async fn to_ask_about(client: &Client) -> Result<Vec<Value>> {
    let added = added(client).await?;
    let mut all = Vec::new();
    for device in own_other_devices(client).await? {
        if let Some(at) = added(&device).filter(|at| at + LATER <= now()) {
            let name = device.display_name().map(crate::trust::tidy);
            all.push(json!({ "id": device.device_id(), "name": name, "at": at }));
        }
    }
    Ok(all)
}

/// The user said that these are theirs.
pub(crate) async fn are_known(active: &Active, ids: &[OwnedDeviceId]) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let client = &active.client;
    let mut known = saved(client).await?.unwrap_or_default();
    for device in own_other_devices(client).await? {
        if ids.iter().any(|id| id == device.device_id()) {
            known.0.insert(mark(&device), None);
        }
    }
    save(client, &known).await
}

/// Takes note that these aren't there any more, neither in the list nor among the keys.
pub(crate) async fn are_gone(active: &Active, devices: &[Device]) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let mut known = saved(&active.client).await?.unwrap_or_default();
    known.gone(&devices.iter().map(mark).collect::<Vec<_>>());
    save(&active.client, &known).await
}

async fn removed(client: &Client) -> Result<BTreeSet<String>> {
    let saved = client.state_store().get_custom_value(REMOVED).await?;
    Ok(saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default())
}

/// Removes devices from the account with `remove`. From then on they get nothing from here, whatever
/// the server says about them: the news of it takes a moment, and the server could keep it back.
pub(crate) async fn remove(
    active: &Active,
    ids: &[OwnedDeviceId],
    remove: impl Future<Output = Result<()>>,
) -> Result<()> {
    let client = &active.client;
    // Asked first, because the news can be here before the answer, and then nobody knows their keys.
    let theirs: Vec<_> = own_other_devices(client)
        .await?
        .iter()
        .filter(|device| ids.iter().any(|id| id == device.device_id()))
        .map(mark)
        .collect();
    remove.await?;
    let _turn = active.own_devices.lock().await;
    let mut all = removed(client).await?;
    all.extend(theirs);
    let value = serde_json::to_vec(&all).expect("valid JSON");
    client
        .state_store()
        .set_custom_value(REMOVED, value)
        .await?;
    shut_out(client).await
}

/// The library forgets that when the server takes a device from the list, and puts it there again.
async fn shut_out(client: &Client) -> Result<()> {
    let removed = removed(client).await?;
    if removed.is_empty() {
        return Ok(());
    }
    for device in own_other_devices(client).await? {
        if !device.is_blacklisted() && removed.contains(&mark(&device)) {
            tracing::warn!("The server shows a device that was removed");
            device.set_local_trust(LocalTrust::BlackListed).await?;
        }
    }
    Ok(())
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
    shut_out(client).await?;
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
    let due = devices
        .iter()
        .filter_map(|device| known.added(&mark(device)));
    let next = due.map(|at| at + LATER).filter(|at| *at > now()).min();
    Ok(next.map(|at| Duration::from_millis(at - now())))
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
                let state = engine.state().await;
                if let Ok(state) = state
                    && state["new_devices"]
                        .as_array()
                        .is_some_and(|all| !all.is_empty())
                {
                    engine.emit("app.state", state);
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
