//! What has to happen when a message gets onto this device, or is deleted here.
//!
//! Messages come in many ways: as news, as older history that is read later, or with a key that
//! arrives after them. The same goes for deletions. So this follows what is stored, however it came.

use std::{sync::Arc, time::Duration};

use matrix_sdk::{
    Room,
    deserialized_responses::TimelineEvent,
    ruma::{
        EventId, OwnedEventId,
        events::room::{message::OriginalSyncRoomMessageEvent, redaction::SyncRoomRedactionEvent},
    },
};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;

use crate::{
    Active, Engine,
    disappearing::{is_deleted, is_deleted_here, is_over, now, on_this_device},
};

/// The server has no files of older messages.
const FILES_LAST: u64 = 30 * 24 * 60 * 60 * 1000;
/// Whether everything that was stored before this existed was looked at.
const LOOKED: &[u8] = b"nacre.stored.looked";

impl Engine {
    pub(crate) fn watch_what_is_stored(&self, active: &Arc<Active>) {
        let Some(cache) = active.client.event_cache() else {
            return;
        };
        let mut stored = cache.subscribe_to_stored_events();
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            {
                let Some(active) = weak.upgrade() else { return };
                let store = active.client.state_store();
                if matches!(store.get_custom_value(LOOKED).await, Ok(None)) {
                    active.look_at_everything().await;
                    let _ = store.set_custom_value(LOOKED, vec![1]).await;
                }
            }
            loop {
                let got = stored.recv().await;
                let Some(active) = weak.upgrade() else { return };
                match got {
                    Ok((room, events)) => {
                        let Some(room) = active.client.get_room(&room) else {
                            continue;
                        };
                        for event in &events {
                            engine.look_at(&active, &room, event).await;
                        }
                    }
                    Err(RecvError::Lagged(_)) => active.look_at_everything().await,
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    async fn look_at(&self, active: &Arc<Active>, room: &Room, event: &TimelineEvent) {
        let raw = event.raw();
        if raw.get_field::<String>("type").ok().flatten().as_deref() == Some("m.room.redaction") {
            let redaction = raw.deserialize_as_unchecked::<SyncRoomRedactionEvent>();
            let rules = room.clone_info().room_version_rules_or_default().redaction;
            if let Ok(redaction) = redaction
                && let Some(message) = redaction.redacts(&rules)
            {
                active.forget_once_deleted(room, message.to_owned());
            }
            return;
        }
        active.look_at_stored(room, event).await;
        if event.encryption_info().is_some()
            && let Ok(message) = raw.deserialize_as_unchecked::<OriginalSyncRoomMessageEvent>()
            && now().saturating_sub(message.origin_server_ts.get().into()) < FILES_LAST
        {
            self.keep_files_of(active, &message, room).await;
        }
    }
}

impl Active {
    async fn look_at_stored(&self, room: &Room, event: &TimelineEvent) {
        let Some(id) = event.event_id() else { return };
        if is_deleted(event.raw()) {
            return self.forget_files_of(id).await;
        }
        if event.encryption_info().is_none() {
            return;
        }
        self.remember_ending(room, id, event.raw()).await;
        // An edit has no time of its own, and can get here after the message ended.
        let content = event.raw().get_field::<Value>("content").ok().flatten();
        let relation = &content.unwrap_or_default()["m.relates_to"];
        if relation["rel_type"] == "m.replace"
            && let Some(first) = relation["event_id"].as_str()
            && let Ok(first) = EventId::parse(first)
            && let Some(first) = on_this_device(room, &first).await
            && (is_deleted(first.raw()) || is_over(first.raw()))
            && let Some(cache) = self.client.event_cache()
            && let Ok((cache, _guard)) = cache.room(room.room_id()).await
            && let Err(error) = cache.empty_our_copies(&[id.to_owned()]).await
        {
            tracing::warn!("The edit of a message that is gone is still here: {error}");
        }
    }

    /// Anyone can ask for a deletion, or be named as the one who did. The files go when the message
    /// on this device did, which happens a moment later.
    fn forget_once_deleted(self: &Arc<Self>, room: &Room, message: OwnedEventId) {
        let (room, weak) = (room.clone(), Arc::downgrade(self));
        self.spawn(async move {
            for wait in [0, 1, 5, 30] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let Some(active) = weak.upgrade() else { return };
                if is_deleted_here(&room, &message).await {
                    return active.forget_files_of(&message).await;
                }
            }
        });
    }

    /// What was stored by earlier versions, or while there was too much at once.
    async fn look_at_everything(&self) {
        let Some(cache) = self.client.event_cache() else {
            return;
        };
        for room in self.client.rooms() {
            match cache.stored_events(room.room_id()).await {
                Ok(events) => {
                    for event in &events {
                        self.look_at_stored(&room, event).await;
                    }
                }
                Err(error) => tracing::warn!("Couldn't look at what is stored: {error}"),
            }
        }
    }
}
