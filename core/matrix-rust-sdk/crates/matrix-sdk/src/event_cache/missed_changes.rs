// Copyright 2026 The Matrix.org Foundation C.I.C.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! What somebody changed while our user ignored them.
//!
//! Not part of the upstream SDK. The homeserver leaves out what an ignored user
//! sends, for good: after that, no sync brings it. In the post-quantum mode
//! nothing is fetched again, because the stored events may be the only copy
//! left. So a message that was edited or deleted meanwhile would stay readable
//! as it was.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use eyeball::Subscriber;
use matrix_sdk_base::{sync::RoomUpdates, sync::Timeline};
use matrix_sdk_common::serde_helpers::{extract_redaction_target, extract_relation};
use ruma::{
    OwnedEventId, OwnedUserId,
    events::{ignored_user_list::IgnoredUserListEventContent, relation::RelationType},
};
use tracing::warn;

use super::{EventCacheError, EventCacheInner, Result};
use crate::{Client, Room, room::MessagesOptions};

/// How far back it looks in a room, in requests and in events for each.
const REQUESTS: usize = 10;
const EVENTS: u16 = 100;
/// So many corrections of one message are taken along.
const MOST_EDITS: usize = 20;
/// Whom it still has to look for, in the store.
const WAITING: &[u8] = b"missed_changes";
/// Whom our user ignored when that was written down last.
const IGNORED: &[u8] = b"missed_changes_ignored";
/// How long it waits before it asks again after a failure, and at most.
const PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(10 * 60);
/// How often it asks for changes whose key isn't here.
const TRIES_WITHOUT_KEY: usize = 9;

/// What came of looking.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Outcome {
    Done,
    /// There are changes that can't be decrypted. The key can still be on its way.
    WithoutKey,
    /// The homeserver couldn't be asked.
    Failed,
}

impl EventCacheInner {
    /// What someone writes whom our user ignores shows nowhere, so it doesn't
    /// count as unread.
    async fn count_unread_of(&self, users: Vec<OwnedUserId>) {
        let Ok(client) = self.client() else { return };

        for room in client.joined_rooms() {
            let mut here = false;
            for user in &users {
                here |= matches!(room.get_member_no_sync(user).await, Ok(Some(_)));
            }
            if !here {
                continue;
            }
            let counted = match self.all_caches_for_room(room.room_id()).await {
                Ok(caches) => caches.room().count_unread_again().await,
                Err(error) => Err(error),
            };
            if let Err(error) = counted {
                warn!("couldn't count what is unread: {error}");
            }
        }
    }

    /// Whenever a user isn't ignored any more, get the edits, reactions and
    /// redactions that they sent meanwhile. Their messages from that time stay
    /// away.
    ///
    /// Nobody asks for these a second time, so whom it has to look for is kept
    /// until the homeserver has answered, also when the application ends.
    pub(super) async fn look_for_missed_changes(
        &self,
        mut ignored: Vec<OwnedUserId>,
        lists: &mut Subscriber<Vec<OwnedUserId>>,
    ) {
        let mut pause = PAUSE;
        let mut waiting = loop {
            let Ok(client) = self.client() else { return };
            // The application can have ended right after our user stopped
            // ignoring someone.
            let known = (load(&client, WAITING).await, load(&client, IGNORED).await);
            // Whoever took what can't be read for nobody would write over it.
            if let (Some(mut waiting), Some(was_ignored)) = known {
                waiting.extend(was_ignored);
                waiting.retain(|user| !ignored.contains(user));
                if save(&client, WAITING, &waiting).await {
                    save(&client, IGNORED, &ignored.iter().cloned().collect()).await;
                }
                break waiting;
            }
            drop(client);
            matrix_sdk_common::sleep::sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        };
        // The application can have ended right after our user ignored someone,
        // before this was counted again.
        self.count_unread_of(ignored.clone()).await;
        let (mut pause, mut tries) = (PAUSE, BTreeMap::<OwnedUserId, usize>::new());

        loop {
            let again = tokio::select! {
                now_ignored = lists.next() => {
                    let Some(now_ignored) = now_ignored else { return };
                    let was: BTreeSet<_> = ignored.iter().cloned().collect();
                    let is: BTreeSet<_> = now_ignored.iter().cloned().collect();
                    self.count_unread_of(was.symmetric_difference(&is).cloned().collect()).await;

                    let before = waiting.clone();
                    // Whoever is ignored once more is looked for afterwards.
                    waiting.extend(ignored);
                    waiting.retain(|user| !now_ignored.contains(user));
                    ignored = now_ignored;
                    if let Ok(client) = self.client() {
                        // Only after that.
                        if save(&client, WAITING, &waiting).await {
                            save(&client, IGNORED, &is).await;
                        }
                    }
                    if waiting == before {
                        continue;
                    }
                    (pause, tries) = (PAUSE, BTreeMap::new());
                    !before.is_empty()
                }
                _ = matrix_sdk_common::sleep::sleep(pause), if !waiting.is_empty() => {
                    pause = (pause * 2).min(LONGEST_PAUSE);
                    true
                }
            };

            let Ok(client) = self.client() else { return };
            if waiting.is_empty() {
                continue;
            }

            let mut left = BTreeSet::new();
            // Whom the homeserver still ignores for our user it leaves out of
            // every answer. It can hear later than this device that they aren't
            // ignored any more.
            let there = ignored_at_the_homeserver(&client).await;
            if let Err(error) = &there {
                warn!("Couldn't ask whom the homeserver ignores: {error}");
            }
            for user in &waiting {
                if !there.as_ref().is_ok_and(|there| !there.contains(user)) {
                    left.insert(user.clone());
                    continue;
                }
                match self.look_for_missed_changes_of(&client, user, again).await {
                    Outcome::Done => continue,
                    Outcome::WithoutKey => {
                        let tries = tries.entry(user.clone()).or_default();
                        *tries += 1;
                        if *tries >= TRIES_WITHOUT_KEY {
                            continue;
                        }
                    }
                    Outcome::Failed => (),
                }
                left.insert(user.clone());
            }
            tries.retain(|user, _| left.contains(user));
            if left != waiting {
                waiting = left;
                save(&client, WAITING, &waiting).await;
            }
        }
    }

    async fn look_for_missed_changes_of(
        &self,
        client: &Client,
        user: &OwnedUserId,
        again: bool,
    ) -> Outcome {
        let mut worst = Outcome::Done;
        for room in client.joined_rooms() {
            if !matches!(room.get_member(user).await, Ok(Some(_))) {
                continue;
            }
            let outcome = self.look_for_missed_changes_in(&room, user, again).await;
            let outcome = outcome.unwrap_or_else(|error| {
                warn!(room_id = ?room.room_id(), "Couldn't look for missed changes: {error}");
                Outcome::Failed
            });
            worst = worst.max(outcome);
        }
        worst
    }

    /// With `again`, what they sent since can be here already, so finding
    /// something that is known doesn't mean that nothing is missing before it.
    async fn look_for_missed_changes_in(
        &self,
        room: &Room,
        user: &OwnedUserId,
        again: bool,
    ) -> Result<Outcome> {
        let mut outcome = Outcome::Done;
        let redaction_rules = room.clone_info().room_version_rules_or_default().redaction;
        let mut token = None::<String>;
        let mut missed = Vec::new();
        // Of several edits only the newest counts.
        let mut edited = HashMap::<OwnedEventId, usize>::new();

        for _ in 0..REQUESTS {
            let mut options = MessagesOptions::backward().from(token.as_deref());
            options.limit = EVENTS.into();
            // Whoever else writes much doesn't use these requests up.
            options.filter.senders = Some(vec![user.clone()]);
            let answer = room
                .messages(options)
                .await
                .map_err(|error| EventCacheError::PaginationError(error.into()))?;

            let theirs =
                answer.chunk.into_iter().filter(|event| event.sender().as_ref() == Some(user));
            let mut knows_the_oldest = false;

            for event in theirs {
                let Some(event_id) = event.event_id().map(ToOwned::to_owned) else { continue };
                knows_the_oldest = self.has_event(room, &event_id).await?;

                let is_change = match extract_relation(event.raw()) {
                    // The server says which one comes last, and the one that was written last
                    // counts. So more than one is taken along, and none that is closed or
                    // that anybody could have made takes the place of a real one.
                    Some((RelationType::Replacement, target)) => {
                        let is_opened = event.encryption_info().is_some();
                        let known = edited.entry(target).or_default();
                        *known += usize::from(is_opened);
                        *known <= MOST_EDITS
                    }
                    Some((RelationType::Annotation, _)) => true,
                    _ => extract_redaction_target(event.raw(), &redaction_rules).is_some(),
                };
                if !is_change || knows_the_oldest {
                    continue;
                }
                if event.kind.is_utd() {
                    outcome = Outcome::WithoutKey;
                } else {
                    missed.push(event);
                }
            }

            // From before they were ignored.
            if knows_the_oldest && !again {
                break;
            }
            token = answer.end;
            if token.is_none() {
                break;
            }
        }

        if missed.is_empty() {
            return Ok(outcome);
        }
        missed.reverse();

        let mut updates = RoomUpdates::default();
        let mut update = matrix_sdk_base::sync::JoinedRoomUpdate::default();
        update.timeline = Timeline { limited: false, prev_batch: None, events: missed };
        updates.joined.insert(room.room_id().to_owned(), update);
        self.handle_room_updates(updates).await?;
        Ok(outcome)
    }

    async fn has_event(&self, room: &Room, event_id: &OwnedEventId) -> Result<bool> {
        let caches = self.all_caches_for_room(room.room_id()).await?;
        Ok(caches.room.find_event(event_id).await?.is_some())
    }
}

async fn ignored_at_the_homeserver(client: &Client) -> crate::Result<BTreeSet<OwnedUserId>> {
    let account = client.account();
    let list = account.fetch_account_data_static::<IgnoredUserListEventContent>().await?;
    let list = list.map(|list| list.deserialize()).transpose()?;
    Ok(list.map(|list| list.ignored_users.into_keys().collect()).unwrap_or_default())
}

/// Nothing if it can't be read right now.
async fn load(client: &Client, key: &[u8]) -> Option<BTreeSet<OwnedUserId>> {
    let saved = client.state_store().get_custom_value(key).await;
    let saved = saved.inspect_err(|error| warn!("Couldn't read whose changes are missing: {error}"));
    let saved = saved.ok()?;
    Some(saved.and_then(|saved| serde_json::from_slice(&saved).ok()).unwrap_or_default())
}

async fn save(client: &Client, key: &[u8], users: &BTreeSet<OwnedUserId>) -> bool {
    let store = client.state_store();
    let saved = if users.is_empty() {
        store.remove_custom_value(key).await.map(drop)
    } else {
        let users = serde_json::to_vec(users).expect("a list of names");
        store.set_custom_value(key, users).await.map(drop)
    };
    if let Err(error) = &saved {
        warn!("Couldn't keep whose changes are missing: {error}");
    }
    saved.is_ok()
}
