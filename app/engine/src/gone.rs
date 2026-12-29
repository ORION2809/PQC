//! Chats that go from the device for good.
//!
//! Whoever deletes a chat on one device wants it gone from the others too. The server can't be the
//! one who says so: this device may have the only copy of what was said, and the server could take
//! it away at will. So the device tells the others itself, encrypted, and only a word from another
//! approved device of the same person counts.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomState, ToDeviceMessage,
    ruma::{
        OwnedRoomId, api::client::membership::joined_rooms, events::AnyToDeviceEventContent,
        serde::Raw,
    },
};
use matrix_sdk_base::crypto::CollectStrategy;
use serde::{Deserialize, Serialize};

use crate::{Active, Engine, Error, Result, disappearing::now, rooms, trust};

const EVENT: &str = "io.github.orion2809.chat_deleted";
const STORE_KEY: &[u8] = b"nacre.gone";
/// An answer that left the server before the chat was deleted can bring it back for a moment.
const LATE: u64 = 60 * 60 * 1000;
/// No word waits longer than this, whether it could be passed on or not.
const LONGEST: u64 = 90 * 24 * 60 * 60 * 1000;

/// A chat that this person deleted, here or on another device.
#[derive(Clone, Serialize, Deserialize)]
struct Gone {
    /// When this device learned it, in milliseconds since 1970.
    at: u64,
    /// The other devices don't know yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tell: bool,
    /// When it went from this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done: Option<u64>,
}

/// Kept in the encrypted store.
#[derive(Default)]
pub(crate) struct GoneChats(tokio::sync::Mutex<()>);

#[derive(Serialize, Deserialize)]
struct Word {
    room: OwnedRoomId,
}

type All = BTreeMap<OwnedRoomId, Gone>;

async fn all(client: &Client) -> All {
    let saved = client.state_store().get_custom_value(STORE_KEY).await;
    let saved = saved.ok().flatten();
    saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

impl Active {
    async fn change_gone(&self, change: impl FnOnce(&mut All)) -> Result<()> {
        let _turn = self.gone.0.lock().await;
        let mut gone = all(&self.client).await;
        change(&mut gone);
        let now = now();
        gone.retain(|_, one| {
            let done = one.done.is_some_and(|done| now > done + LATE);
            now < one.at + LONGEST && (one.tell || !done)
        });
        let saved = serde_json::to_vec(&gone)?;
        let store = self.client.state_store();
        store
            .set_custom_value(STORE_KEY, saved)
            .await
            .map_err(|error| {
                tracing::error!("What was deleted couldn't be saved: {error}");
                Error::new("internal", "That couldn’t be saved.")
            })?;
        Ok(())
    }

    /// The person is in this chat again, so an older word about it doesn't count any more.
    pub(crate) async fn is_back(&self, room: &Room) -> Result<()> {
        if all(&self.client).await.contains_key(room.room_id()) {
            self.change_gone(|gone| drop(gone.remove(room.room_id())))
                .await?;
        }
        Ok(())
    }

    /// Delete a chat here, with everything that belongs to it, and let the other devices know.
    pub(crate) async fn delete_chat(&self, room: &Room) -> Result<()> {
        if room.state() != RoomState::Left {
            room.leave().await?;
        }
        let word = Gone {
            at: now(),
            tell: true,
            done: None,
        };
        let id = room.room_id().to_owned();
        self.change_gone(|gone| drop(gone.insert(id, word))).await?;
        self.clear(room).await?;
        self.gone_now(room).await
    }

    async fn gone_now(&self, room: &Room) -> Result<()> {
        let id = room.room_id();
        self.change_gone(|gone| {
            if let Some(one) = gone.get_mut(id) {
                one.done = Some(now());
            }
        })
        .await
    }

    /// Files, words that can be searched, and everything else that this device has of a chat.
    async fn clear(&self, room: &Room) -> Result<()> {
        self.timelines.lock().await.remove(room.room_id().as_str());
        if let Some(cache) = self.client.event_cache() {
            match cache.stored_events(room.room_id()).await {
                Ok(events) => {
                    for event in events {
                        self.forget_all_of(&event).await;
                    }
                }
                // Better the chat without its files than not at all.
                Err(error) => tracing::warn!("The files of a chat stay: {error}"),
            }
        }
        self.forget_endings_in(room.room_id()).await;
        // Another device may have made the server forget it already.
        if room.state() == RoomState::Joined || room.forget().await.is_err() {
            room.forget_here().await?;
        }
        Ok(())
    }

    /// Tell this person's other devices what was deleted, unless they know.
    pub(crate) async fn tell_what_is_gone(&self) -> Result<()> {
        let gone = all(&self.client).await;
        for (room, _) in gone.into_iter().filter(|(_, one)| one.tell) {
            let content: Raw<AnyToDeviceEventContent> =
                Raw::new(&Word { room: room.clone() })?.cast_unchecked();
            let devices = trust::own_other_devices(&self.client).await?;
            if !devices.is_empty() {
                let failed = self
                    .client
                    .encryption()
                    .encrypt_and_send_raw_to_device(
                        devices.iter().collect(),
                        EVENT,
                        content,
                        CollectStrategy::IdentityBasedStrategy,
                    )
                    .await?;
                if !failed.is_empty() {
                    tracing::info!("{} devices can't be told that a chat is gone", failed.len());
                }
            }
            self.change_gone(|gone| {
                if let Some(one) = gone.get_mut(&room) {
                    one.tell = false;
                }
            })
            .await?;
        }
        Ok(())
    }

    /// Another device of this person says that a chat was deleted there.
    async fn hear_what_is_gone(&self, message: ToDeviceMessage) -> Result<()> {
        if !trust::is_from_own_device(&self.client, &message) {
            return Err(Error::bad_request("It isn’t from an approved device."));
        }
        let Word { room } = message
            .raw
            .get_field("content")?
            .ok_or_else(|| Error::bad_request("It’s empty."))?;
        let word = Gone {
            at: now(),
            tell: false,
            done: None,
        };
        self.change_gone(|gone| {
            gone.entry(room).or_insert(word);
        })
        .await
    }

    /// Take the chats away that this person deleted. Says whether the list of chats changed.
    pub(crate) async fn drop_deleted(&self) -> Result<bool> {
        let client = &self.client;
        // Looked up first, so that nothing that happens meanwhile is judged by an older answer.
        let gone = all(client).await;
        let here: Vec<_> = client
            .rooms()
            .into_iter()
            .map(|room| (room.state(), room))
            .collect();
        let there = client.send(joined_rooms::v3::Request::new()).await?;
        let mut changed = false;
        for (before, room) in here {
            if room.state() != before {
                continue;
            }
            let id = room.room_id();
            let joined = there.joined_rooms.iter().any(|one| one == id);
            match (before, gone.contains_key(id)) {
                // Joined again since then.
                (_, true) if joined => self.is_back(&room).await?,
                (RoomState::Joined | RoomState::Left | RoomState::Banned, true) => {
                    // One that can't be cleared now doesn't keep the others here.
                    match self.clear(&room).await {
                        Ok(()) => self.gone_now(&room).await?,
                        Err(error) => tracing::warn!("Couldn't clear a deleted chat: {error}"),
                    }
                    changed = true;
                }
                // Only the server says that this person isn't in it any more. It stays to be read.
                (RoomState::Joined, false) if !joined && rooms::is_shut_out(&room).await => {
                    room.left_elsewhere().await?;
                    changed = true;
                }
                // The server had it wrong before, or it was joined again elsewhere.
                (RoomState::Left | RoomState::Banned, false) if joined => {
                    room.joined_elsewhere().await?;
                    changed = true;
                }
                // An invitation that was answered with no elsewhere. There's nothing in it.
                (RoomState::Left, false) if rooms::was_only_an_invitation(&room) => {
                    match room.forget().await {
                        Ok(()) => changed = true,
                        Err(error) => tracing::info!("An old invitation stays: {error}"),
                    }
                }
                _ => (),
            }
        }
        Ok(changed)
    }
}

impl Engine {
    pub(crate) fn watch_gone(&self, active: &Arc<Active>) {
        let kinds = vec![EVENT.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        let mut messages = Box::pin(messages);
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            while let Some(message) = messages.next().await {
                let Some(active) = weak.upgrade() else { return };
                if let Err(error) = active.hear_what_is_gone(message).await {
                    tracing::warn!("Ignored a word about a deleted chat: {error}");
                    continue;
                }
                engine.look_for_deleted(&active).await;
            }
        });
    }

    pub(crate) async fn look_for_deleted(&self, active: &Active) {
        match active.drop_deleted().await {
            Ok(true) => match rooms::room_list(active).await {
                Ok(list) => self.emit("rooms.list", list),
                Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
            },
            Ok(false) => (),
            Err(error) => tracing::debug!("Couldn't look for deleted chats: {error}"),
        }
        let told = tokio::time::timeout(Duration::from_secs(30), active.tell_what_is_gone()).await;
        if let Ok(Err(error)) = told {
            tracing::info!("The other devices don't know yet what was deleted: {error}");
        }
    }
}
