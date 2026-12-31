//! What a device tells a new one of the same user, and all of them when one is removed.
//!
//! Whoever signs in on another device has only the server there to ask who their contacts are, and who
//! is out of a group. It could show the new device somebody else, or an older state that this user signed
//! once, though the device that they had until then knows better. So that one tells the new one what it
//! knows, encrypted, as soon as the new one is approved.

use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    sync::Arc,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, RoomMemberships, ToDeviceMessage,
    encryption::identities::Device,
    ruma::{
        OwnedDeviceId, OwnedRoomId, OwnedUserId, UserId, events::AnyToDeviceEventContent,
        serde::Raw,
    },
};
use matrix_sdk_base::crypto::CollectStrategy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::{Active, Engine, Result, blocked, devices, let_in, timer, trust};

const KIND: &str = "io.github.orion2809.known";
const KEY: &[u8] = b"nacre.own.known";
/// The devices that were told.
const TOLD: &[u8] = b"nacre.own.told";
/// The server takes 64 KB for one message, and encrypted it's a third longer.
const AT_ONCE: usize = 200;

/// As whom somebody is known: the fingerprint of their identity.
type Who = BTreeMap<OwnedUserId, String>;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    people: Who,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    blocked: blocked::People,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<OwnedRoomId, let_in::Known>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    timers: BTreeMap<OwnedRoomId, timer::Said>,
    /// The devices of this user that were removed, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    out: BTreeMap<OwnedDeviceId, u64>,
    /// The devices that this user has. The server may have shown a new one somebody else's.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    devices: BTreeSet<String>,
}

fn in_parts<K: Ord, V>(all: BTreeMap<K, V>) -> Vec<BTreeMap<K, V>> {
    let mut parts = Vec::new();
    let mut all = all.into_iter().peekable();
    while all.peek().is_some() {
        parts.push(all.by_ref().take(AT_ONCE).collect());
    }
    parts
}

/// The people in this user's chats whose identity they went on with. Not those whom the others in a group
/// know as somebody else.
async fn contacts(client: &Client) -> Result<Who> {
    let (mut all, mut unclear) = (BTreeSet::new(), BTreeSet::new());
    for room in client.joined_rooms() {
        let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
        let there = there.iter().map(|member| member.user_id().to_owned());
        let there: Vec<_> = there.filter(|user| user != room.own_user_id()).collect();
        unclear.extend(let_in::known_otherwise(&room, there.clone()).await?);
        all.extend(there);
    }
    let mut who = Who::new();
    for user in all.difference(&unclear) {
        let identity = client.encryption().get_user_identity(user).await?;
        let identity = identity.filter(|identity| !identity.needs_approval());
        if let Some(name) = identity.and_then(|identity| identity.fingerprint()) {
            who.insert(user.clone(), name);
        }
    }
    Ok(who)
}

/// Tell the user's other devices which ones were removed. The server could keep that to itself, and
/// then they would go on giving them everything.
pub(crate) async fn tell_who_is_out(client: &Client) -> Result<()> {
    let out = devices::who_is_out(client).await?;
    let devices = trust::devices_to_tell(client).await?;
    if out.is_empty() || devices.is_empty() {
        return Ok(());
    }
    let known = Known {
        out,
        ..Known::default()
    };
    send(client, devices.iter().collect(), &known).await?;
    Ok(())
}

/// Everything that a new device should know, in parts that fit into a message.
async fn all(client: &Client) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    for out in in_parts(devices::who_is_out(client).await?) {
        parts.push(Known {
            out,
            ..Known::default()
        });
    }
    parts.push(Known {
        devices: devices::seen_here(client).await?,
        ..Known::default()
    });
    for people in in_parts(contacts(client).await?) {
        parts.push(Known {
            people,
            ..Known::default()
        });
    }
    for blocked in in_parts(blocked::all(client).await?) {
        parts.push(Known {
            blocked,
            ..Known::default()
        });
    }
    let mut timers = BTreeMap::new();
    for room in client.joined_rooms() {
        let id = room.room_id().to_owned();
        if let Some(said) = timer::said(&room).await? {
            timers.insert(id.clone(), said);
        }
        if let Some(group) = let_in::known(&room).await? {
            parts.push(Known {
                groups: BTreeMap::from([(id, group)]),
                ..Known::default()
            });
        }
    }
    for timers in in_parts(timers) {
        parts.push(Known {
            timers,
            ..Known::default()
        });
    }
    Ok(parts)
}

/// Tell those of the user's approved devices that this one hasn't told yet. To be called whenever they
/// change, and now and then, because the server may not have taken it. Returns whether all were reached.
/// The user still has to say whether the `unclear` ones are theirs.
pub(crate) async fn tell_new_ones(
    client: &Client,
    devices: &[&Device],
    unclear: &[&Device],
) -> Result<bool> {
    let store = client.state_store();
    let mut names: BTreeSet<_> = devices.iter().map(|device| devices::mark(device)).collect();
    let told: Option<BTreeSet<String>> = match store.get_custom_value(TOLD).await? {
        Some(told) => Some(serde_json::from_slice(&told)?),
        None => None,
    };
    if told.is_none() {
        names.extend(unclear.iter().map(|device| devices::mark(device)));
    }
    let mut all_know = true;
    // Those that were there before this one know at least as much.
    if let Some(told) = &told {
        let new = devices
            .iter()
            .copied()
            .filter(|device| !told.contains(&devices::mark(device)));
        let (out, new): (Vec<_>, Vec<_>) = new.partition(|device| device.is_blacklisted());
        // One that wasn't reached isn't told yet, and neither is one that may come back.
        for device in out {
            names.remove(&devices::mark(device));
        }
        if !new.is_empty() {
            for missed in tell(client, &new).await? {
                all_know = false;
                let missed = new.iter().find(|device| *device.device_id() == missed);
                if let Some(device) = missed {
                    names.remove(&devices::mark(device));
                }
            }
        }
    }
    if told.as_ref() != Some(&names) {
        store
            .set_custom_value(TOLD, serde_json::to_vec(&names)?)
            .await?;
    }
    Ok(all_know)
}

/// Those that didn't get all of it.
async fn tell(client: &Client, devices: &[&Device]) -> Result<BTreeSet<OwnedDeviceId>> {
    let mut missed = BTreeSet::new();
    for part in all(client).await? {
        missed.extend(send(client, devices.to_vec(), &part).await?);
    }
    Ok(missed)
}

/// Those that it didn't reach.
async fn send(client: &Client, devices: Vec<&Device>, known: &Known) -> Result<Vec<OwnedDeviceId>> {
    let content: Raw<AnyToDeviceEventContent> = Raw::new(known)?.cast_unchecked();
    let strategy = CollectStrategy::IdentityBasedStrategy;
    let missed = client
        .encryption()
        .encrypt_and_send_raw_to_device(devices, KIND, content, strategy)
        .await?;
    if !missed.is_empty() {
        tracing::warn!(
            "{} devices don't hear what this one knows yet",
            missed.len()
        );
    }
    Ok(missed.into_iter().map(|(_, device)| device).collect())
}

/// The user went on with somebody's new identity here, so all their devices do.
pub(crate) async fn tell_about(client: &Client, user: &UserId) -> Result<()> {
    let identity = client.encryption().get_user_identity(user).await?;
    let identity = identity.filter(|identity| !identity.needs_approval());
    let Some(name) = identity.and_then(|identity| identity.fingerprint()) else {
        return Ok(());
    };
    let devices = trust::devices_to_tell(client).await?;
    if devices.is_empty() {
        return Ok(());
    }
    let known = Known {
        people: Who::from([(user.to_owned(), name)]),
        ..Known::default()
    };
    send(client, devices.iter().collect(), &known).await?;
    Ok(())
}

/// As whom another device of this user knows people.
pub(crate) async fn load(client: &Client) -> Result<Who> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

async fn hear(active: &Active, message: ToDeviceMessage) -> Result<Vec<OwnedUserId>> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let client = &active.client;
    let Some(by) = trust::own_device_of(client, &message).await else {
        tracing::warn!("Somebody else says what this user knows");
        return Ok(Vec::new());
    };
    let Some(known) = message.raw.get_field::<Known>("content")? else {
        return Ok(Vec::new());
    };
    let people: Vec<_> = known.people.keys().cloned().collect();
    if !people.is_empty() {
        let _turn = TURN.lock().await;
        let mut all = load(client).await?;
        all.extend(known.people);
        let all = serde_json::to_vec(&all)?;
        client.state_store().set_custom_value(KEY, all).await?;
    }
    if !known.out.is_empty() {
        devices::are_out(active, known.out).await?;
    }
    if !known.devices.is_empty() {
        devices::heard(active, devices::mark(&by), known.devices).await?;
    }
    if !known.blocked.is_empty() {
        blocked::hear(active, &known.blocked).await?;
    }
    for (room, group) in known.groups {
        let_in::hear(client, &room, group).await?;
    }
    for (room, said) in known.timers {
        timer::hear(client, &room, said).await?;
    }
    Ok(people)
}

impl Engine {
    pub(crate) fn hear_what_is_known(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let kinds = vec![KIND.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        active.spawn(async move {
            let mut messages = pin!(messages);
            while let Some(message) = messages.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                match hear(&active, message).await {
                    Ok(people) if people.is_empty() => (),
                    Ok(people) => engine.emit("trust.identities", json!({ "people": people })),
                    Err(error) => {
                        tracing::warn!("Didn't note what another device knows: {error}");
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::UserId;

    use super::*;

    #[test]
    fn what_is_known_goes_in_parts_and_all_of_it() {
        let all: BTreeMap<_, _> = (0..2 * AT_ONCE + 1).map(|one| (one, ())).collect();
        let parts = in_parts(all.clone());
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| part.len() <= AT_ONCE));
        assert_eq!(parts.into_iter().flatten().collect::<BTreeMap<_, _>>(), all);
        assert!(in_parts(BTreeMap::<u8, u8>::new()).is_empty());

        // About the longest that somebody's address and fingerprint get here.
        let people = (0..AT_ONCE).map(|number| {
            let user = format!("@somebody{number:050}:152-67-174-226.sslip.io");
            (UserId::parse(user).unwrap(), "f".repeat(64))
        });
        let known = Known {
            people: people.collect(),
            ..Known::default()
        };
        assert!(serde_json::to_string(&known).unwrap().len() < 45_000);
    }
}
