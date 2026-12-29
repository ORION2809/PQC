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

use std::collections::HashSet;

use matrix_sdk_base::{event_cache::Event, sync::RoomUpdates, sync::Timeline};
use matrix_sdk_common::serde_helpers::{extract_redaction_target, extract_relation};
use ruma::{OwnedEventId, OwnedUserId, events::relation::RelationType};
use tracing::warn;

use super::{EventCacheError, EventCacheInner, Result};
use crate::{Room, room::MessagesOptions};

/// How far back it looks in a room, in requests and in events for each.
const REQUESTS: usize = 10;
const EVENTS: u16 = 100;

impl EventCacheInner {
    /// Get the edits, reactions and redactions of users who were ignored until
    /// now. Their messages from that time stay away.
    pub(super) async fn look_for_missed_changes(&self, users: &[OwnedUserId]) {
        let Ok(client) = self.client() else { return };

        for room in client.joined_rooms() {
            for user in users {
                if !matches!(room.get_member(user).await, Ok(Some(_))) {
                    continue;
                }
                if let Err(error) = self.look_for_missed_changes_in(&room, user).await {
                    warn!(room_id = ?room.room_id(), "Couldn't look for missed changes: {error}");
                }
            }
        }
    }

    async fn look_for_missed_changes_in(&self, room: &Room, user: &OwnedUserId) -> Result<()> {
        let redaction_rules = room.clone_info().room_version_rules_or_default().redaction;
        let mut token = None::<String>;
        let mut missed = Vec::new();
        // Of several edits only the newest counts.
        let mut edited = HashSet::<OwnedEventId>::new();

        for _ in 0..REQUESTS {
            let mut options = MessagesOptions::backward().from(token.as_deref());
            options.limit = EVENTS.into();
            let answer = room
                .messages(options)
                .await
                .map_err(|error| EventCacheError::PaginationError(error.into()))?;

            let theirs = answer.chunk.into_iter().filter(|event| event.sender().as_ref() == Some(user));
            let mut knows_the_oldest = false;

            for event in theirs {
                let Some(event_id) = event.event_id().map(ToOwned::to_owned) else { continue };
                knows_the_oldest = self.has_event(room, &event_id).await?;

                let is_change = match extract_relation(event.raw()) {
                    Some((RelationType::Replacement, target)) => edited.insert(target),
                    Some((RelationType::Annotation, _)) => true,
                    _ => extract_redaction_target(event.raw(), &redaction_rules).is_some(),
                };
                if is_change && !knows_the_oldest && !event.kind.is_utd() {
                    missed.push(event);
                }
            }

            // From before they were ignored.
            if knows_the_oldest {
                break;
            }
            token = answer.end;
            if token.is_none() {
                break;
            }
        }

        if missed.is_empty() {
            return Ok(());
        }
        missed.reverse();

        let mut updates = RoomUpdates::default();
        let mut update = matrix_sdk_base::sync::JoinedRoomUpdate::default();
        update.timeline = Timeline { limited: false, prev_batch: None, events: missed };
        updates.joined.insert(room.room_id().to_owned(), update);
        self.handle_room_updates(updates).await
    }

    async fn has_event(&self, room: &Room, event_id: &OwnedEventId) -> Result<bool> {
        let caches = self.all_caches_for_room(room.room_id()).await?;
        Ok(caches.room.find_event(event_id).await?.is_some())
    }
}
