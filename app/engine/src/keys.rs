//! Keys of messages that this device can't open.
//!
//! A key can get to the backup after this device has read it: another device of the same person was
//! out of reach for a while, for example. So the backup is asked again when such a message comes or
//! shows.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use matrix_sdk::{
    Room,
    deserialized_responses::{TimelineEvent, TimelineEventKind},
    event_cache::DecryptionRetryRequest,
    ruma::{OwnedRoomId, OwnedUserId, UserId},
};
use matrix_sdk_ui::timeline::{EncryptedMessage, MsgLikeKind, TimelineItem, TimelineItemContent};
use tokio::sync::Semaphore;

use crate::{Active, Error, clock::surely_now};

/// Most keys come by themselves a moment later. Another device tries its uploads again after a
/// minute.
const WAITS: [Duration; 5] = [
    Duration::from_secs(4),
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(3 * 60),
    Duration::from_secs(30 * 60),
];
/// Whoever opens a chat a day later wants the app to look again.
const FORGOTTEN: Duration = Duration::from_secs(24 * 60 * 60);
/// Someone who started over has thousands of messages that nothing opens any more.
const AT_MOST: usize = 300;

pub(crate) struct Missing {
    /// With who sent the message, until the key is there.
    asked: Mutex<HashMap<(OwnedRoomId, String), (Instant, Option<OwnedUserId>)>>,
    /// Not all at once.
    turns: Semaphore,
}

impl Default for Missing {
    fn default() -> Self {
        Self {
            asked: Mutex::default(),
            turns: Semaphore::new(2),
        }
    }
}

/// Whether one more key is looked for. One person's messages take half at most of what the others leave, so that two
/// or three leave room for the next. The user's own always have theirs.
fn is_room_for(from_them: usize, under_way: usize, is_ours: bool) -> bool {
    if is_ours {
        return from_them < AT_MOST;
    }
    let left = AT_MOST.saturating_sub(under_way - from_them);
    from_them < left / 2
}

impl Missing {
    fn is_done(&self, key: &(OwnedRoomId, String)) {
        let mut asked = self.asked.lock().expect("not poisoned");
        if let Some((_, from)) = asked.get_mut(key) {
            *from = None;
        }
    }
}

/// The key that is missing for this message.
fn missing(item: &TimelineItem) -> Option<(&UserId, &str)> {
    let event = item.as_event()?;
    let TimelineItemContent::MsgLike(message) = event.content() else {
        return None;
    };
    match &message.kind {
        MsgLikeKind::UnableToDecrypt(EncryptedMessage::MegolmV1AesSha2 { session_id, .. }) => {
            Some((event.sender(), session_id))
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
        for (sender, session) in items.filter_map(|item| missing(item)) {
            self.look_for_key(room, sender, session);
        }
    }

    /// The same for a message that just came, also when nobody looks at its chat. The list of chats
    /// would have nothing to show, and nobody would be told of it.
    pub(crate) fn look_for_key_of(&self, room: &Room, event: &TimelineEvent) {
        const A_DAY: u64 = 24 * 60 * 60 * 1000;
        if let TimelineEventKind::UnableToDecrypt { utd_info, .. } = &event.kind
            && let Some(session) = &utd_info.session_id
            && let Some(sent) = event.timestamp()
            && let Some(sender) = event.sender()
            && surely_now().saturating_sub(sent.get().into()) < A_DAY
        {
            self.look_for_key(room, &sender, session);
        }
    }

    fn look_for_key(&self, room: &Room, sender: &UserId, session: &str) {
        let key = (room.room_id().to_owned(), session.to_owned());
        {
            let mut asked = self.missing.asked.lock().expect("not poisoned");
            asked.retain(|_, (since, _)| since.elapsed() < FORGOTTEN);
            let from_them = asked
                .values()
                .filter(|(_, from)| from.as_deref() == Some(sender));
            let from_them = from_them.count();
            // Those that were found, or looked for to the end, aren't looked for any more.
            let under_way = asked.values().filter(|(_, from)| from.is_some()).count();
            let is_ours = sender == room.own_user_id();
            if asked.contains_key(&key) || !is_room_for(from_them, under_way, is_ours) {
                return;
            }
            asked.insert(key.clone(), (Instant::now(), Some(sender.to_owned())));
        }
        let backup = self.client.encryption().symmetric_backup();
        let missing = self.missing.clone();
        let cache = self.client.event_cache().cloned();
        self.spawn(async move {
            let (room, session) = &key;
            // The key can be here already: the app was closed, or its disk was full, before the message could be
            // opened with it. Nobody else tries that again, and the backup only says that it has nothing new.
            if let Some(cache) = cache {
                cache.request_decryption(DecryptionRetryRequest {
                    room_id: room.clone(),
                    utd_session_ids: [session.clone()].into(),
                    refresh_info_session_ids: Default::default(),
                });
            }
            for wait in WAITS {
                tokio::time::sleep(wait).await;
                // Without a connection nobody knows whether the backup has it.
                for later in std::iter::repeat_n(60, 60).chain(std::iter::repeat_n(900, 90)) {
                    let Ok(turn) = missing.turns.acquire().await else {
                        return;
                    };
                    let found = backup.restore_one(room, session).await;
                    drop(turn);
                    match found.map_err(Error::from) {
                        Ok(true) => {
                            crate::senders::look();
                            return missing.is_done(&key);
                        }
                        Ok(false) => break,
                        Err(error) => {
                            tracing::info!("The backup didn't give a key: {error}");
                            if !error.is_for_now() {
                                break;
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(later)).await;
                }
            }
            missing.is_done(&key);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_people_dont_use_up_the_search_for_keys() {
        let (mut all, mut of) = (0, vec![]);
        for _ in 0..4 {
            let mut theirs = 0;
            while is_room_for(theirs, all, false) {
                theirs += 1;
                all += 1;
            }
            of.push(theirs);
        }
        assert_eq!(of[0], AT_MOST / 2);
        assert!(
            of.iter().all(|theirs| *theirs > 10) && all < AT_MOST,
            "{of:?}"
        );
        assert!(is_room_for(0, AT_MOST, true) && !is_room_for(AT_MOST, AT_MOST, true));
    }
}
