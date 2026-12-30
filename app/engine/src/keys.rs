//! Keys of messages that this device can't open.
//!
//! A key can get to the backup after this device has read it: another device of the same person was
//! out of reach for a while, for example. So the backup is asked again when such a message comes or
//! shows.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use matrix_sdk::{
    Room,
    deserialized_responses::{TimelineEvent, TimelineEventKind},
    ruma::OwnedRoomId,
};
use matrix_sdk_ui::timeline::{EncryptedMessage, MsgLikeKind, TimelineItem, TimelineItemContent};
use tokio::sync::Semaphore;

use crate::{Active, disappearing::now};

/// Most keys come by themselves a moment later. Another device tries its uploads again after a
/// minute.
const WAITS: [Duration; 4] = [
    Duration::from_secs(4),
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
];
/// Someone who started over has thousands of messages that nothing opens any more.
const AT_MOST: usize = 300;

pub(crate) struct Missing {
    asked: Mutex<HashSet<(OwnedRoomId, String)>>,
    /// Not all at once.
    turns: Arc<Semaphore>,
}

impl Default for Missing {
    fn default() -> Self {
        Self {
            asked: Mutex::default(),
            turns: Arc::new(Semaphore::new(2)),
        }
    }
}

/// The key that is missing for this message.
fn missing(item: &TimelineItem) -> Option<&str> {
    let TimelineItemContent::MsgLike(message) = item.as_event()?.content() else {
        return None;
    };
    match &message.kind {
        MsgLikeKind::UnableToDecrypt(EncryptedMessage::MegolmV1AesSha2 { session_id, .. }) => {
            Some(session_id)
        }
        _ => None,
    }
}

impl Active {
    /// Look in the backup for the keys of messages that just showed.
    pub(crate) fn look_for_keys<'a>(
        &self,
        room: &Room,
        items: impl Iterator<Item = &'a Arc<TimelineItem>>,
    ) {
        for session in items.filter_map(|item| missing(item)) {
            self.look_for_key(room, session);
        }
    }

    /// The same for a message that just came, also when nobody looks at its chat. The list of chats
    /// would have nothing to show, and nobody would be told of it.
    pub(crate) fn look_for_key_of(&self, room: &Room, event: &TimelineEvent) {
        const A_DAY: u64 = 24 * 60 * 60 * 1000;
        if let TimelineEventKind::UnableToDecrypt { utd_info, .. } = &event.kind
            && let Some(session) = &utd_info.session_id
            && let Some(sent) = event.timestamp()
            && now().saturating_sub(sent.get().into()) < A_DAY
        {
            self.look_for_key(room, session);
        }
    }

    fn look_for_key(&self, room: &Room, session: &str) {
        let key = (room.room_id().to_owned(), session.to_owned());
        {
            let mut asked = self.missing.asked.lock().expect("not poisoned");
            if asked.len() >= AT_MOST || !asked.insert(key.clone()) {
                return;
            }
        }
        let backup = self.client.encryption().symmetric_backup();
        let turns = self.missing.turns.clone();
        self.spawn(async move {
            let (room, session) = key;
            for wait in WAITS {
                tokio::time::sleep(wait).await;
                let Ok(_turn) = turns.acquire().await else {
                    return;
                };
                match backup.restore_one(&room, &session).await {
                    Ok(true) => return,
                    Ok(false) => (),
                    Err(error) => tracing::info!("The backup didn't give a key: {error}"),
                }
            }
        });
    }
}
