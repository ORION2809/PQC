//! Keys that open nothing any more.
//!
//! The server had every message, sealed, and could have kept it. So a message that was deleted, or
//! has disappeared, isn't gone for whoever has such a copy and gets hold of this device: its key is
//! still here, and in the backup. One key opens up to a hundred messages of one day, and it has to
//! stay as long as one of them is there. After that it goes.
//!
//! Losing a key that is still needed would be worse than keeping one for too long. So one goes only
//! when nothing here has needed it for two days by the server's clock, and only from chats that are
//! here from their first message to their newest.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use matrix_sdk::{
    Client, Room, RoomState,
    room::MessagesOptions,
    ruma::{
        OwnedEventId, OwnedRoomId, RoomId, events::ignored_user_list::IgnoredUserListEventContent,
        uint,
    },
};
use matrix_sdk_ui::sync_service::State;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Active, Engine, Result, disappearing};

const STORE_KEY: &[u8] = b"nacre.spent_keys";
/// Whoever sends uses a key for one day at most.
const SPARE: u64 = 2 * 24 * 60 * 60 * 1000;
/// After the start everything that came meanwhile has to get here first.
const FIRST: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(12 * 60 * 60);

/// What is known of the keys of one chat. Each has a value of its own, written when that chat is done: in two years
/// there are a hundred thousand keys, and the app is locked or closed long before all have been looked at.
#[derive(Default, Serialize, Deserialize)]
struct Chat {
    /// When it was looked for the last time. All times are the server's, in milliseconds since 1970.
    looked: u64,
    /// Since when a key wasn't needed.
    keys: BTreeMap<String, u64>,
    needed_by: Needs,
}

/// A message for each key that still needs it. As long as that one is there, nothing else has to be looked at.
type Needs = BTreeMap<String, OwnedEventId>;

/// When all chats were done for the last time. Earlier versions had everything in here.
#[derive(Default, Serialize, Deserialize)]
struct Spent {
    looked: u64,
    #[serde(default, skip_serializing)]
    keys: BTreeMap<OwnedRoomId, BTreeMap<String, u64>>,
    #[serde(default, skip_serializing)]
    needed_by: BTreeMap<OwnedRoomId, Needs>,
}

/// How long a key stays, and how long to wait before the first look and between two of them.
fn times() -> (u64, Duration, Duration) {
    // So that a test doesn't take two days.
    #[cfg(debug_assertions)]
    if let Some(short) = std::env::var("NACRE_SPARE_KEYS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        let often = Duration::from_millis(short);
        return (short, often, often);
    }
    (SPARE, FIRST, EVERY)
}

fn key(room: &RoomId) -> Vec<u8> {
    format!("nacre.spent_keys {room}").into_bytes()
}

async fn saved<T: Default + DeserializeOwned>(client: &Client, key: &[u8]) -> T {
    let saved = client.state_store().get_custom_value(key).await;
    let saved = saved.ok().flatten();
    saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

async fn save(client: &Client, key: &[u8], what: &impl Serialize) -> Result<()> {
    let store = client.state_store();
    store
        .set_custom_value(key, serde_json::to_vec(what)?)
        .await
        .map_err(disappearing::internal)?;
    Ok(())
}

/// Nothing of a chat that went from this device.
pub(crate) async fn forget(client: &Client, room: &RoomId) {
    let _ = client.state_store().remove_custom_value(&key(room)).await;
}

/// Gives each chat what an earlier version knew of it.
async fn divide(client: &Client, mut all: Spent) -> Result<Spent> {
    if all.keys.is_empty() && all.needed_by.is_empty() {
        return Ok(all);
    }
    for room in client.rooms() {
        let id = room.room_id();
        let one = Chat {
            looked: 0,
            keys: all.keys.remove(id).unwrap_or_default(),
            needed_by: all.needed_by.remove(id).unwrap_or_default(),
        };
        if !one.keys.is_empty() || !one.needed_by.is_empty() {
            save(client, &key(id), &one).await?;
        }
    }
    save(client, STORE_KEY, &all).await?;
    Ok(all)
}

/// The keys of a chat that no message on this device needs. Nothing if that can't be said, because
/// messages may be missing here.
async fn unneeded(
    room: &Room,
    before: &Needs,
    needed_by: &mut Needs,
) -> Result<Option<Vec<String>>> {
    let client = room.client();
    let keys = client.encryption().room_keys_here(room.room_id()).await?;
    let Some(cache) = client.event_cache().filter(|_| !keys.is_empty()) else {
        return Ok(None);
    };
    let has_gaps = cache.has_gaps(room.room_id()).await;
    if has_gaps.map_err(disappearing::internal)? || has_blocked(room).await? {
        return Ok(None);
    }
    let mut unneeded = Vec::new();
    for key in keys {
        let id = room.room_id();
        if let Some(needs) = before.get(&key)
            && let Some(event) = disappearing::on_this_device(room, needs).await
            && !disappearing::is_deleted(event.raw())
        {
            needed_by.insert(key, needs.clone());
            continue;
        }
        let events = cache.stored_events_of_session(id, &key).await;
        let events = events.map_err(disappearing::internal)?;
        // The newest one stays the longest.
        let needs = events
            .iter()
            .filter(|event| !disappearing::is_deleted(event.raw()))
            .max_by_key(|event| event.timestamp());
        match needs {
            Some(event) => {
                if let Some(event) = event.event_id() {
                    needed_by.insert(key, event.to_owned());
                }
            }
            None => unneeded.push(key),
        }
        // It's in no hurry, and a phone has other things to do.
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(Some(unneeded))
}

/// Whether the newest event that the server has is here, too.
async fn is_up_to_date(room: &Room) -> Result<bool> {
    let mut newest = MessagesOptions::backward();
    newest.limit = uint!(1);
    let newest = room.messages(newest).await?.chunk;
    let Some(id) = newest.first().and_then(|event| event.event_id()) else {
        return Ok(false);
    };
    Ok(disappearing::on_this_device(room, &id).await.is_some())
}

/// What a blocked person changes isn't here, and is looked for when they're unblocked.
async fn has_blocked(room: &Room) -> Result<bool> {
    let list = room
        .client()
        .account()
        .account_data::<IgnoredUserListEventContent>()
        .await?;
    let Some(list) = list.map(|list| list.deserialize()).transpose()? else {
        return Ok(false);
    };
    for user in list.ignored_users.keys() {
        if room.get_member_no_sync(user).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Active {
    async fn drop_spent_keys(&self, spare: u64, every: Duration) -> Result<()> {
        // Only the server's clock counts. One that is set by hand could end two days at once.
        let Some(now) = crate::clock::there_for_sure() else {
            return Ok(());
        };
        // And not alone: one that goes back for a moment could make two days of a minute, and the keys would be gone
        // before the messages come that it holds back.
        let today = crate::clock::written_down().max(now);
        let now = now.min(crate::clock::surely_now());
        let encryption = self.client.encryption();
        // So that a chat which was done today isn't looked at again after a break.
        let is_done = |looked: u64| (looked..looked + every.as_millis() as u64).contains(&now);
        let all = saved::<Spent>(&self.client, STORE_KEY).await;
        // A phone breaks its connection many times a day, and there can be thousands of keys.
        if is_done(all.looked) {
            return Ok(());
        }
        let mut all = divide(&self.client, all).await?;
        for room in self.client.rooms() {
            // One that this user left, or that somebody else ended, can still be read here.
            let is_over = matches!(room.state(), RoomState::Left | RoomState::Banned);
            if room.state() != RoomState::Joined && !is_over {
                continue;
            }
            let id = room.room_id();
            let before = saved::<Chat>(&self.client, &key(id)).await;
            if is_done(before.looked) {
                continue;
            }
            let mut spent = Chat {
                looked: now,
                ..Chat::default()
            };
            let unneeded = match unneeded(&room, &before.needed_by, &mut spent.needed_by).await {
                Ok(Some(unneeded)) => unneeded,
                Ok(None) if before.keys.is_empty() => continue,
                Ok(None) => {
                    // The two days begin anew once it can be said again.
                    spent.needed_by = before.needed_by;
                    vec![]
                }
                Err(error) => {
                    tracing::warn!("Couldn't look for keys that open nothing: {error}");
                    continue;
                }
            };
            // Nothing more comes there.
            let mut up_to_date = is_over.then_some(true);
            for key in unneeded {
                let since = before.keys.get(&key);
                let since = since.copied().unwrap_or(today).min(today);
                if now.saturating_sub(since) >= spare {
                    if up_to_date.is_none() {
                        up_to_date = Some(is_up_to_date(&room).await.unwrap_or(false));
                    }
                    if up_to_date == Some(true) {
                        // From the backup first. It's found again as long as it's here.
                        let backup = encryption.symmetric_backup();
                        match backup.forget_session(id, &key).await {
                            Ok(()) => {
                                encryption.forget_room_key(id, &key).await?;
                                continue;
                            }
                            Err(error) => {
                                tracing::info!("A key stays in the backup for now: {error}");
                            }
                        }
                    }
                }
                spent.keys.insert(key, since);
            }
            save(&self.client, &key(id), &spent).await?;
        }
        all.looked = now;
        save(&self.client, STORE_KEY, &all).await
    }
}

impl Engine {
    pub(crate) fn watch_spent_keys(&self, active: &Arc<Active>) {
        let weak = Arc::downgrade(active);
        let mut state = active.sync.state();
        active.spawn(async move {
            let (spare, first, every) = times();
            let mut wait = first;
            loop {
                while !matches!(state.get(), State::Running) {
                    if state.next().await.is_none() {
                        return;
                    }
                }
                // Without a break in the connection since then, everything is here.
                let broken = async { while let Some(State::Running) = state.next().await {} };
                if tokio::time::timeout(wait, broken).await.is_ok() {
                    wait = first;
                    continue;
                }
                let Some(active) = weak.upgrade() else { return };
                if let Err(error) = active.drop_spent_keys(spare, every).await {
                    tracing::warn!("Keys that open nothing stay for now: {error}");
                }
                wait = every;
            }
        });
    }
}
