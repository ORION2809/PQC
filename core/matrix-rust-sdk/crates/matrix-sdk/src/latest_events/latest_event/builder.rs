// Copyright 2025 The Matrix.org Foundation C.I.C.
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

use std::{
    collections::HashMap,
    ops::{ControlFlow, Deref},
};

pub use matrix_sdk_base::latest_event::{LatestEventValue, LocalLatestEventValue};
use matrix_sdk_base::{deserialized_responses::TimelineEvent, store::SerializableEventContent};
use ruma::{
    OwnedEventId, OwnedTransactionId, TransactionId, UserId,
    events::{
        AnyMessageLikeEventContent, AnySyncStateEvent, AnySyncTimelineEvent, SyncStateEvent,
        relation::Replacement,
        room::{
            member::MembershipChange,
            message::{MessageType, Relation, RoomMessageEventContent},
            power_levels::RoomPowerLevels,
            redaction::RoomRedactionEventContent,
        },
    },
};
use tracing::error;

use super::NeedMoreEvents;
use crate::{
    Room,
    event_cache::{RFindMapOutcome, RoomEventCache, edits::latest_valid_edit},
    room::Invite,
    send_queue::{LocalEcho, LocalEchoContent, RoomSendQueueUpdate},
};

/// The maximum number of stored chunks [`Builder::new_remote`] reads, past the
/// in-memory ones, to find a candidate.
pub(super) const MAX_STORED_CHUNKS_TO_SCAN: usize = 10;

/// A builder of [`LatestEventValue`]s.
pub(super) struct Builder;

/// The one that the open chat shows, wherever it stands.
#[cfg(feature = "experimental-search")]
async fn latest_edit_anywhere(
    room_event_cache: &RoomEventCache,
    original: &TimelineEvent,
    found: &TimelineEvent,
) -> Option<TimelineEvent> {
    let edits = room_event_cache.find_event_with_latest_edits(original.event_id()?).await;
    let (_, mut edits) = edits.ok()??;
    // Of very many edits the cache gives only some.
    edits.push(found.clone());
    latest_valid_edit(original, edits)
}

impl Builder {
    /// Create a new [`LatestEventValue::Remote`].
    ///
    /// It reads up to `max_stored_chunks` stored chunks past the in-memory
    /// ones.
    pub async fn new_remote(
        room_event_cache: &RoomEventCache,
        current_event: LatestEventValue,
        own_user_id: &UserId,
        power_levels: Option<&RoomPowerLevels>,
        max_stored_chunks: usize,
    ) -> (Option<LatestEventValue>, NeedMoreEvents) {
        // If we are computing a value from the Event Cache, it's because we
        // have received an update from the Event Cache. This update falls in
        // two categories: either an event has been added or updated, or the
        // room has been emptied (via `EventCache::clear_all_rooms` for
        // example).
        //
        // We consider the room has been emptied by default. If we are able to
        // scan at least one in-memory event, we consider the room has not been
        // emptied.
        let mut room_has_been_emptied = true;
        let mut current_value_must_be_erased = false;

        // Track the edits of each event, the most recent one first.
        let mut edits_of_event: HashMap<OwnedEventId, Vec<TimelineEvent>> = HashMap::new();
        let mut original = None;

        let outcome = room_event_cache
            .rfind_map_event_until_gap_by(max_stored_chunks, |event| {
                // At least one event lives in-memory: we consider the room is not empty.
                room_has_been_emptied = false;

                match filter_timeline_event(
                    event,
                    current_event.event_id().as_ref(),
                    own_user_id,
                    power_levels,
                ) {
                    // Let's continue, event is not suitable.
                    ControlFlow::Continue(FilterContinue {
                        current_value_must_be_erased: erased,
                        edited_event_id,
                    }) => {
                        // Not as in the upstream SDK, where the last one that
                        // was looked at decided: an older event doesn't bring
                        // back what was deleted.
                        current_value_must_be_erased |= erased;

                        if let Some(edited_event_id) = edited_event_id {
                            // This is an edit. Whether it's valid can only be said
                            // once we have the event.
                            edits_of_event.entry(edited_event_id).or_default().push(event.clone());
                        }

                        None
                    }

                    // Stop! We found a suitable event!
                    ControlFlow::Break(()) => {
                        // Return the latest valid edit of the event or the
                        // event itself if there's none.
                        let edits = event.event_id().and_then(|id| edits_of_event.remove(id));
                        let edit = edits
                            .and_then(|edits| latest_valid_edit(event, edits.into_iter().rev()));
                        original = Some(event.clone());
                        Some(edit.unwrap_or_else(|| event.clone()))
                    }
                }
            })
            .await;

        let need_more_events = match outcome {
            Ok(RFindMapOutcome::Found(event)) => {
                // Not as in the upstream SDK: the server can send an edit before its event, and
                // the search ends at the event.
                #[cfg(feature = "experimental-search")]
                let event = match original {
                    Some(original) => {
                        let edit = latest_edit_anywhere(room_event_cache, &original, &event).await;
                        edit.unwrap_or(event)
                    }
                    None => event,
                };
                #[cfg(not(feature = "experimental-search"))]
                drop(original);
                return (Some(LatestEventValue::Remote(event)), NeedMoreEvents::No);
            }
            Ok(RFindMapOutcome::ReachedGap) => NeedMoreEvents::Yes,
            Ok(RFindMapOutcome::ReachedStart | RFindMapOutcome::ReachedLimit) => NeedMoreEvents::No,
            Err(err) => {
                error!("Failed to look for a latest event candidate: {err}");
                NeedMoreEvents::No
            }
        };

        // When the room has been emptied, we must erase any previous value.
        if room_has_been_emptied {
            current_value_must_be_erased = true;
        }

        (current_value_must_be_erased.then(LatestEventValue::default), need_more_events)
    }

    pub async fn new_remote_for_invite(room: &Room) -> LatestEventValue {
        let (event_id, inviter_id) = room
            .invite_details()
            .await
            .map(|Invite { invitee, inviter_id, .. }| {
                let event = invitee.event();

                (
                    // If the event is a stripped state event, it has no event
                    // ID. This is acceptable.
                    event.event_id().map(ToOwned::to_owned),
                    Some(inviter_id),
                )
            })
            .unwrap_or_else(|_| (None, None));

        LatestEventValue::RemoteInvite { event_id, inviter: inviter_id }
    }

    /// Create a new [`LatestEventValue::LocalIsSending`] or
    /// [`LatestEventValue::LocalCannotBeSent`].
    pub async fn new_local(
        send_queue_update: &RoomSendQueueUpdate,
        buffer_of_values_for_local_events: &mut BufferOfValuesForLocalEvents,
        room_event_cache: &RoomEventCache,
        current_event: LatestEventValue,
        own_user_id: &UserId,
        power_levels: Option<&RoomPowerLevels>,
    ) -> Option<LatestEventValue> {
        match send_queue_update {
            // A new local event is being sent.
            //
            // Let's create the `LatestEventValue` and push it in the buffer of values.
            RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id,
                content: local_echo_content,
            }) => match local_echo_content {
                LocalEchoContent::Event { serialized_event: serialized_event_content, .. } => {
                    Some(match serialized_event_content.deserialize() {
                        Ok(content) => {
                            // Not part of the upstream SDK: it was queued before
                            // this app started, and is here already.
                            if buffer_of_values_for_local_events
                                .position(transaction_id)
                                .is_some()
                            {
                                return Self::new_local_or_remote(
                                    buffer_of_values_for_local_events,
                                    room_event_cache,
                                    current_event,
                                    own_user_id,
                                    power_levels,
                                )
                                .await;
                            }

                            // Not part of the upstream SDK: new words for what the
                            // list shows, which wait to be sent.
                            if let Some((edited, value)) = new_words(
                                &content,
                                serialized_event_content,
                                &current_event,
                                buffer_of_values_for_local_events,
                            ) {
                                buffer_of_values_for_local_events
                                    .push(transaction_id.to_owned(), value.clone());
                                buffer_of_values_for_local_events
                                    .edited
                                    .insert(transaction_id.to_owned(), edited);

                                return Some(value);
                            }

                            if filter_any_message_like_event_content(
                                content,
                                current_event.event_id().as_ref(),
                            )
                            .is_break()
                            {
                                let local_value = LocalLatestEventValue {
                                    timestamp: crate::server_clock::there(),
                                    content: serialized_event_content.clone(),
                                };

                                // Also after one that can't be sent: this one can.
                                let value = LatestEventValue::LocalIsSending(local_value);

                                buffer_of_values_for_local_events
                                    .push(transaction_id.to_owned(), value.clone());

                                value
                            } else {
                                return None;
                            }
                        }

                        Err(error) => {
                            error!(
                                ?error,
                                "Failed to deserialize an event from `RoomSendQueueUpdate::NewLocalEvent`"
                            );

                            return None;
                        }
                    })
                }

                LocalEchoContent::React { .. } => None,

                // TODO: Rework the latest event system to handle local
                // redactions. This will require mixing the processing of local
                // and remote events since a local redaction will target a
                // previous remote event.
                LocalEchoContent::Redaction { .. } => None,
            },

            // A local event has been cancelled before being sent.
            //
            // Remove the calculated `LatestEventValue` from the buffer of
            // values, and return the last `LatestEventValue` or calculate a new
            // one.
            RoomSendQueueUpdate::CancelledLocalEvent { transaction_id } => {
                let or = if let Some(position) =
                    buffer_of_values_for_local_events.position(transaction_id)
                {
                    buffer_of_values_for_local_events.remove(position);

                    // We have cancelled a local value. If there is no more
                    // local values, and if there is no candidate for the Event
                    // Cache, we must generate some value, here
                    // `LatestEventValue::None`, to erase any existing value.
                    Some(LatestEventValue::None)
                } else {
                    None
                };

                Self::new_local_or_remote(
                    buffer_of_values_for_local_events,
                    room_event_cache,
                    current_event,
                    own_user_id,
                    power_levels,
                )
                .await
                .or(or)
            }

            // A local event has successfully been sent!
            //
            // Mark all “cannot be sent” values as “is sending” after the one
            // matching `transaction_id`. Indeed, if an event has been sent, it
            // means the send queue is working, so if any value has been marked
            // as “cannot be sent”, it must be marked as “is sending”. Then,
            // remove the calculated `LatestEventValue` from the buffer of
            // values. Finally, return the last `LatestEventValue` or calculate
            // a new one.
            RoomSendQueueUpdate::SentEvent { transaction_id, event_id } => {
                if let Some(position) = buffer_of_values_for_local_events.position(transaction_id) {
                    // Not part of the upstream SDK: new words stand where the
                    // old ones stood, and not above what came after them.
                    let is_edit =
                        buffer_of_values_for_local_events.edited.contains_key(transaction_id);
                    let (_, value) = buffer_of_values_for_local_events.remove(position);
                    let is_over = is_edit && current_event.timestamp() > value.timestamp();

                    // The sent event is the last of the buffer. Let's compute a
                    // proper “detached” one if and only if the sent one was the
                    // last local one: not from the buffer, not from the Event
                    // Cache!.
                    if !is_over && buffer_of_values_for_local_events.last().is_none() {
                        // Try to resolve to a remote value from the event cache
                        // first. The remote echo might already have been
                        // processed before we get here.
                        if let Ok(Some(_)) = room_event_cache.find_event(event_id).await
                            && let (Some(latest_event_value), _) = Self::new_remote(
                                room_event_cache,
                                current_event,
                                own_user_id,
                                power_levels,
                                MAX_STORED_CHUNKS_TO_SCAN,
                            )
                            .await
                        {
                            return Some(latest_event_value);
                        }

                        match value {
                            LatestEventValue::LocalIsSending(local_value)
                            | LatestEventValue::LocalCannotBeSent(local_value)
                            // Technically impossible, but it's not harmful to handle this that way.
                            | LatestEventValue::LocalHasBeenSent { value: local_value, .. } => {
                                // Not part of the upstream SDK: it counts from
                                // when it got there, which can be much later
                                // than when it was written.
                                let timestamp = if is_edit {
                                    local_value.timestamp
                                } else {
                                    crate::server_clock::there().max(local_value.timestamp)
                                };
                                let value = LocalLatestEventValue { timestamp, ..local_value };
                                return Some(LatestEventValue::LocalHasBeenSent { event_id: event_id.clone(), value })
                            }
                            LatestEventValue::Remote(_) | LatestEventValue::RemoteInvite { .. } | LatestEventValue::None => unreachable!("Impossible to get a remote `LatestEventValue`"),
                        };
                    }
                }

                Self::new_local_or_remote(
                    buffer_of_values_for_local_events,
                    room_event_cache,
                    current_event,
                    own_user_id,
                    power_levels,
                )
                .await
            }

            // A local event has been replaced by another one.
            //
            // Replace the latest event value matching `transaction_id` in the
            // buffer if it exists (note: it should!), and return the last
            // `LatestEventValue` or calculate a new one.
            RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id,
                new_content: new_serialized_event_content,
            } => {
                if let Some(position) = buffer_of_values_for_local_events.position(transaction_id) {
                    match new_serialized_event_content.deserialize() {
                        Ok(content) => {
                            if filter_any_message_like_event_content(
                                content,
                                current_event.event_id().as_ref(),
                            )
                            .is_break()
                            {
                                buffer_of_values_for_local_events.replace_content(
                                    position,
                                    new_serialized_event_content.clone(),
                                );
                            } else {
                                buffer_of_values_for_local_events.remove(position);
                            }
                        }

                        Err(error) => {
                            error!(
                                ?error,
                                "Failed to deserialize an event from `RoomSendQueueUpdate::ReplacedLocalEvent`"
                            );

                            return None;
                        }
                    }
                }

                Self::new_local_or_remote(
                    buffer_of_values_for_local_events,
                    room_event_cache,
                    current_event,
                    own_user_id,
                    power_levels,
                )
                .await
            }

            // An error has occurred.
            //
            // Mark the latest event value matching `transaction_id`, and all
            // its following values, as “cannot be sent” if the error isn't
            // recoverable, and as "sending" if the error was recoverable.
            RoomSendQueueUpdate::SendError { transaction_id, is_recoverable, .. } => {
                if *is_recoverable {
                    // If the room send queue error is recoverable, the send
                    // queue may retry to send it in a short while, so the event
                    // should still be considered sending. Leave it to that, at
                    // this point.
                    buffer_of_values_for_local_events.mark_is_sending(transaction_id);
                } else {
                    // If the error isn't recoverable, mark as a true "cannot be
                    // sent".
                    buffer_of_values_for_local_events.mark_cannot_be_sent(transaction_id);
                }

                Self::new_local_or_remote(
                    buffer_of_values_for_local_events,
                    room_event_cache,
                    current_event,
                    own_user_id,
                    power_levels,
                )
                .await
            }

            // A local event has been unwedged and sending is being retried.
            //
            // Mark the latest event value matching `transaction_id`, and all
            // its following values, as “is sending”.
            RoomSendQueueUpdate::RetryEvent { transaction_id } => {
                buffer_of_values_for_local_events.mark_is_sending(transaction_id);

                Self::new_local_or_remote(
                    buffer_of_values_for_local_events,
                    room_event_cache,
                    current_event,
                    own_user_id,
                    power_levels,
                )
                .await
            }

            // A media upload has made progress.
            //
            // Nothing to do here.
            RoomSendQueueUpdate::MediaUpload { .. } => None,
        }
    }

    /// Get the last [`LatestEventValue`] from the local latest event values if
    /// any, or create a new [`LatestEventValue`] from the remote events.
    ///
    /// If the buffer of latest event values is not empty, let's return the last
    /// one. Otherwise, it means we no longer have any local event: let's
    /// fallback on remote event!
    async fn new_local_or_remote(
        buffer_of_values_for_local_events: &mut BufferOfValuesForLocalEvents,
        room_event_cache: &RoomEventCache,
        current_event: LatestEventValue,
        own_user_id: &UserId,
        power_levels: Option<&RoomPowerLevels>,
    ) -> Option<LatestEventValue> {
        let local = buffer_of_values_for_local_events.last().map(|(_, value)| value.clone());

        // Not part of the upstream SDK: what couldn't be sent stays until somebody does
        // something about it, and a large file is on its way for minutes. What others
        // wrote since then is newer.
        if let Some(value) = local {
            let time = value.timestamp();
            let remote = Self::new_remote(
                room_event_cache,
                current_event,
                own_user_id,
                power_levels,
                MAX_STORED_CHUNKS_TO_SCAN,
            )
            .await
            .0
            .filter(|remote| remote.timestamp() > time);

            Some(remote.unwrap_or(value))
        } else {
            Self::new_remote(
                room_event_cache,
                current_event,
                own_user_id,
                power_levels,
                MAX_STORED_CHUNKS_TO_SCAN,
            )
            .await
            .0
        }
    }
}

/// Not part of the upstream SDK: in the words of an edit that waits, the message
/// that they are for.
const CHANGES: &str = "nacre.changes";

/// Not part of the upstream SDK: what the latest event says with this edit, if
/// it's one of the latest event. It keeps its time. The latest event can be
/// changed already, by an edit that still waits.
fn new_words(
    edit: &AnyMessageLikeEventContent,
    serialized: &SerializableEventContent,
    current: &LatestEventValue,
    buffer: &BufferOfValuesForLocalEvents,
) -> Option<(OwnedEventId, LatestEventValue)> {
    #[derive(serde::Deserialize)]
    struct RelatesTo {
        rel_type: Option<String>,
        event_id: Option<OwnedEventId>,
    }
    #[derive(serde::Deserialize)]
    struct Content {
        #[serde(rename = "m.relates_to")]
        relates_to: Option<RelatesTo>,
    }

    let AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent {
        relates_to: Some(Relation::Replacement(Replacement { event_id, .. })),
        ..
    }) = edit
    else {
        return None;
    };

    let is_shown = match current {
        LatestEventValue::Remote(event) if event.event_id() == Some(event_id) => true,
        LatestEventValue::Remote(event) => {
            // What is shown can be an edit itself.
            let content = event.raw().get_field::<Content>("content").ok()??;
            let relates_to = content.relates_to?;
            relates_to.rel_type.as_deref() == Some("m.replace")
                && relates_to.event_id.as_ref() == Some(event_id)
        }
        LatestEventValue::LocalHasBeenSent { event_id: sent, .. } => sent == event_id,
        LatestEventValue::LocalIsSending(_) | LatestEventValue::LocalCannotBeSent(_) => buffer
            .last()
            .is_some_and(|(transaction_id, _)| buffer.edited.get(transaction_id) == Some(event_id)),
        LatestEventValue::None | LatestEventValue::RemoteInvite { .. } => false,
    };
    if !is_shown {
        return None;
    }

    let mut new_content: serde_json::Value =
        serialized.raw().0.get_field("m.new_content").ok()??;
    // They say for which message they are. It can be over while they wait.
    new_content.as_object_mut()?.insert(CHANGES.to_owned(), serde_json::json!(event_id));
    let new_content = ruma::serde::Raw::new(&new_content).ok()?.cast_unchecked();
    let value = LatestEventValue::LocalIsSending(LocalLatestEventValue {
        timestamp: current.timestamp()?,
        content: SerializableEventContent::from_raw(new_content, "m.room.message".to_owned()),
    });
    Some((event_id.clone(), value))
}

/// Not part of the upstream SDK: the same for an edit that waits since before
/// this app started. Its words are what the list showed then, and nothing says
/// any more for which event.
fn same_words(
    edit: &AnyMessageLikeEventContent,
    serialized: &SerializableEventContent,
    current: &LatestEventValue,
) -> Option<(OwnedEventId, LatestEventValue)> {
    let AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent {
        relates_to: Some(Relation::Replacement(Replacement { event_id, .. })),
        ..
    }) = edit
    else {
        return None;
    };
    let (LatestEventValue::LocalIsSending(shown) | LatestEventValue::LocalCannotBeSent(shown)) =
        current
    else {
        return None;
    };
    let words: serde_json::Value = serialized.raw().0.get_field("m.new_content").ok()??;
    let mut shown_words: serde_json::Value =
        shown.content.raw().0.deserialize_as_unchecked().ok()?;
    shown_words.as_object_mut()?.remove(CHANGES);
    (words == shown_words)
        .then(|| (event_id.clone(), LatestEventValue::LocalIsSending(shown.clone())))
}

/// A buffer of the current [`LatestEventValue`] computed for local events seen
/// by the send queue. It is used by
/// [`LatestEvent::buffer_of_values_for_local_events`].
///
/// The system does only receive [`RoomSendQueueUpdate`]s. It's not designed to
/// iterate over local events in the send queue when a local event is changed
/// (cancelled, or updated for example). That's why we keep our own buffer here.
/// Imagine the system receives 4 [`RoomSendQueueUpdate`]:
///
/// 1. [`RoomSendQueueUpdate::NewLocalEvent`]: new local event,
/// 2. [`RoomSendQueueUpdate::NewLocalEvent`]: new local event,
/// 3. [`RoomSendQueueUpdate::ReplacedLocalEvent`]: replaced the first local
///    event,
/// 4. [`RoomSendQueueUpdate::CancelledLocalEvent`]: cancelled the second local
///    event.
///
/// `NewLocalEvent`s will trigger the computation of new `LatestEventValue`s,
/// but `CancelledLocalEvent` for example doesn't hold any information to
/// compute a new `LatestEventValue`, so we need to remember the previous
/// values, until the local events are sent and removed from this buffer.
///
/// Another reason why we need a buffer is to handle wedged local event. Imagine
/// the system receives 3 [`RoomSendQueueUpdate`]:
///
/// 1. [`RoomSendQueueUpdate::NewLocalEvent`]: new local event,
/// 2. [`RoomSendQueueUpdate::NewLocalEvent`]: new local event,
/// 3. [`RoomSendQueueUpdate::SendError`]: the first local event has failed to
///    be sent.
///
/// Not as in the upstream SDK: only the event that failed is marked as “cannot
/// be sent”. The send queue goes on behind it here, so the following ones are
/// still being sent.
///
/// This type isolates a couple of methods designed to manage these specific
/// behaviours.
#[derive(Debug)]
pub(super) struct BufferOfValuesForLocalEvents {
    buffer: Vec<(OwnedTransactionId, LatestEventValue)>,
    /// Not part of the upstream SDK: the values that are new words for something
    /// that was sent before, and for what.
    edited: HashMap<OwnedTransactionId, OwnedEventId>,
}

impl BufferOfValuesForLocalEvents {
    /// Create a new [`BufferOfValuesForLocalEvents`].
    pub fn new() -> Self {
        Self { buffer: Vec::with_capacity(2), edited: HashMap::new() }
    }

    /// Not part of the upstream SDK: what the send queue holds from before this
    /// app started, or before it was locked.
    /// `current` is what the list shows.
    pub fn fill(&mut self, echoes: Vec<LocalEcho>, current: &LatestEventValue) {
        for LocalEcho { transaction_id, content } in echoes {
            let LocalEchoContent::Event { serialized_event, send_handle, send_error } = content
            else {
                continue;
            };
            let Ok(content) = serialized_event.deserialize() else { continue };
            if self.position(&transaction_id).is_some() {
                continue;
            }
            let value = if let Some((edited, value)) =
                new_words(&content, &serialized_event, current, self)
                    .or_else(|| same_words(&content, &serialized_event, current))
            {
                self.edited.insert(transaction_id.clone(), edited);
                let (LatestEventValue::LocalIsSending(value)
                | LatestEventValue::LocalCannotBeSent(value)) = value
                else {
                    continue;
                };
                value
            } else if filter_any_message_like_event_content(content, None).is_break() {
                LocalLatestEventValue {
                    timestamp: crate::server_clock::there_at(send_handle.created_at),
                    content: serialized_event,
                }
            } else {
                continue;
            };
            let value = match send_error {
                Some(_) => LatestEventValue::LocalCannotBeSent(value),
                None => LatestEventValue::LocalIsSending(value),
            };
            self.push(transaction_id, value);
        }
    }

    /// Not part of the upstream SDK: whether this is about something in the
    /// send queue that isn't known here. The app can have been closed right
    /// after it was written, before the store heard that it's the latest one.
    pub fn misses(&self, update: &RoomSendQueueUpdate) -> bool {
        match update {
            RoomSendQueueUpdate::SendError { transaction_id, .. }
            | RoomSendQueueUpdate::RetryEvent { transaction_id }
            | RoomSendQueueUpdate::ReplacedLocalEvent { transaction_id, .. } => {
                self.position(transaction_id).is_none()
            }
            _ => false,
        }
    }

    /// Get the last [`LatestEventValue`].
    fn last(&self) -> Option<&(OwnedTransactionId, LatestEventValue)> {
        self.buffer.last()
    }

    /// Same as [`Self::last`], without its transaction.
    pub fn last_value(&self) -> Option<&LatestEventValue> {
        self.last().map(|(_, value)| value)
    }

    /// Find the position of the [`LatestEventValue`] matching `transaction_id`.
    fn position(&self, transaction_id: &TransactionId) -> Option<usize> {
        self.buffer
            .iter()
            .position(|(transaction_id_candidate, _)| transaction_id == transaction_id_candidate)
    }

    /// Push a new [`LatestEventValue`].
    ///
    /// # Panics
    ///
    /// Panics if `value` is not of kind [`LatestEventValue::LocalIsSending`] or
    /// [`LatestEventValue::LocalCannotBeSent`].
    fn push(&mut self, transaction_id: OwnedTransactionId, value: LatestEventValue) {
        assert!(value.is_local(), "`value` must be a local `LatestEventValue`");

        self.buffer.push((transaction_id, value));
    }

    /// Replace the content of the [`LatestEventValue`] at position `position`.
    ///
    /// # Panics
    ///
    /// Panics if:
    ///
    /// - `position` is strictly greater than buffer's length,
    /// - the [`LatestEventValue`] is not of kind
    ///   [`LatestEventValue::LocalIsSending`] or
    ///   [`LatestEventValue::LocalCannotBeSent`].
    fn replace_content(&mut self, position: usize, new_content: SerializableEventContent) {
        let (_, value) = self.buffer.get_mut(position).expect("`position` must be valid");

        match value {
            LatestEventValue::LocalIsSending(LocalLatestEventValue { content, .. })
            | LatestEventValue::LocalCannotBeSent(LocalLatestEventValue { content, .. }) => {
                *content = new_content;
            }

            _ => panic!("`value` must be either `LocalIsSending` or `LocalCannotBeSent`"),
        }
    }

    /// Remove the [`LatestEventValue`] at position `position`.
    ///
    /// # Panics
    ///
    /// Panics if `position` is strictly greater than buffer's length.
    fn remove(&mut self, position: usize) -> (OwnedTransactionId, LatestEventValue) {
        let removed = self.buffer.remove(position);
        self.edited.remove(&removed.0);
        removed
    }

    /// Mark the `LatestEventValue` matching `transaction_id` as “cannot be
    /// sent”.
    ///
    /// Not as in the upstream SDK, where all the following values go along. Our
    /// send queue goes on with the next event after one that can't be sent.
    fn mark_cannot_be_sent(&mut self, transaction_id: &TransactionId) {
        if let Some(position) = self.position(transaction_id)
            && let (_, value) = &mut self.buffer[position]
            && let LatestEventValue::LocalIsSending(content) = value
        {
            *value = LatestEventValue::LocalCannotBeSent(content.clone());
        }
    }

    /// Mark the `LatestEventValue` matching `transaction_id` as “is sending”.
    ///
    /// Only this one, too: another one that can't be sent waits until somebody
    /// tries it again, and nothing more would ever be heard of it.
    fn mark_is_sending(&mut self, transaction_id: &TransactionId) {
        if let Some(position) = self.position(transaction_id)
            && let (_, value) = &mut self.buffer[position]
            && let LatestEventValue::LocalCannotBeSent(content) = value
        {
            *value = LatestEventValue::LocalIsSending(content.clone());
        }
    }
}

/// The [`ControlFlow::Continue`] value used by the filters.
#[derive(Debug)]
pub struct FilterContinue {
    /// Whether the current [`LatestEventValue`] must be erased or not.
    current_value_must_be_erased: bool,
    /// When the event is a replacement, this is the targeted event ID.
    edited_event_id: Option<OwnedEventId>,
}

/// Build the [`ControlFlow::Break`] for the filters.
fn filter_break() -> ControlFlow<(), FilterContinue> {
    ControlFlow::Break(())
}

/// Build the [`ControlFlow::Continue`] for the filters.
fn filter_continue() -> ControlFlow<(), FilterContinue> {
    ControlFlow::Continue(FilterContinue {
        current_value_must_be_erased: false,
        edited_event_id: None,
    })
}

/// Build the [`ControlFlow::Continue`] with erasing, for the filters.
fn filter_continue_with_erasing() -> ControlFlow<(), FilterContinue> {
    ControlFlow::Continue(FilterContinue {
        current_value_must_be_erased: true,
        edited_event_id: None,
    })
}

/// Build the [`ControlFlow::Continue`] with an edited event ID, for the
/// filters.
fn filter_continue_with_edit(edited_event_id: OwnedEventId) -> ControlFlow<(), FilterContinue> {
    ControlFlow::Continue(FilterContinue {
        current_value_must_be_erased: false,
        edited_event_id: Some(edited_event_id),
    })
}

/// Filter a [`TimelineEvent`].
///
/// Be careful:
///
/// - `event` is the current event in the collection of events that is scanned.
/// - `current_value_event_id` is the event ID of the current
///   [`LatestEventValue`].
pub fn filter_timeline_event(
    event: &TimelineEvent,
    current_value_event_id: Option<&OwnedEventId>,
    own_user_id: &UserId,
    power_levels: Option<&RoomPowerLevels>,
) -> ControlFlow<(), FilterContinue> {
    // Cast the event into an `AnySyncTimelineEvent`. If deserializing fails, we
    // ignore the event.
    let event = match event.raw().deserialize() {
        Ok(event) => event,
        Err(error) => {
            error!(
                ?error,
                "Failed to deserialize the event when looking for a suitable latest event"
            );

            return filter_continue();
        }
    };

    match event {
        AnySyncTimelineEvent::MessageLike(message_like_event) => {
            match message_like_event.original_content() {
                Some(any_message_like_event_content) => filter_any_message_like_event_content(
                    any_message_like_event_content,
                    current_value_event_id,
                ),

                // The event has been redacted. Where that was done on this device alone, because its
                // time was over, no redaction follows that would say so.
                None => {
                    if current_value_event_id.is_some_and(|id| **id == *message_like_event.event_id()) {
                        filter_continue_with_erasing()
                    } else {
                        filter_continue()
                    }
                }
            }
        }

        AnySyncTimelineEvent::State(state) => {
            filter_any_sync_state_event(state, own_user_id, power_levels)
        }
    }
}

fn filter_any_message_like_event_content(
    event: AnyMessageLikeEventContent,
    current_value_event_id: Option<&OwnedEventId>,
) -> ControlFlow<(), FilterContinue> {
    match event {
        // `m.room.message`
        AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent {
            msgtype,
            relates_to,
            ..
        }) => {
            // Don't show incoming verification requests.
            if let MessageType::VerificationRequest(_) = msgtype {
                return filter_continue();
            }

            // Not all relations are accepted. Let's filter them.
            match relates_to {
                Some(Relation::Replacement(Replacement { event_id, .. })) => {
                    // Edits are suitable as latest events if and only if the
                    // targeted event is also suitable. Let's remember this
                    // edit, and the associated targeted event ID.
                    filter_continue_with_edit(event_id)
                }

                _ => filter_break(),
            }
        }

        // `org.matrix.msc3381.poll.start` `m.call.invite` `m.rtc.notification`
        // `m.sticker`
        AnyMessageLikeEventContent::UnstablePollStart(_)
        | AnyMessageLikeEventContent::CallInvite(_)
        | AnyMessageLikeEventContent::RtcNotification(_)
        | AnyMessageLikeEventContent::Sticker(_) => filter_break(),

        // `m.room.redaction`
        AnyMessageLikeEventContent::RoomRedaction(RoomRedactionEventContent {
            redacts, ..
        }) => {
            // A redaction is not suitable.
            //
            // However, this redaction targets the current `LatestEventValue`!
            // It means the current value must be erased.
            if redacts.as_ref() == current_value_event_id {
                filter_continue_with_erasing()
            } else {
                filter_continue()
            }
        }

        // `m.room.encrypted`
        AnyMessageLikeEventContent::RoomEncrypted(_) => {
            // **explicitly** not suitable.
            filter_continue()
        }

        // Everything else is considered not suitable.
        _ => filter_continue(),
    }
}

fn filter_any_sync_state_event(
    event: AnySyncStateEvent,
    own_user_id: &UserId,
    power_levels: Option<&RoomPowerLevels>,
) -> ControlFlow<(), FilterContinue> {
    match event {
        AnySyncStateEvent::RoomMember(SyncStateEvent::Original(member)) => {
            match member.membership_change() {
                MembershipChange::Knocked => {
                    let can_accept_or_decline_knocks = match power_levels {
                        Some(room_power_levels) => {
                            room_power_levels.user_can_invite(own_user_id)
                                || room_power_levels
                                    .user_can_kick_user(own_user_id, &member.state_key)
                        }
                        None => false,
                    };

                    // The current user can act on the knock changes, so they
                    // should be displayed
                    if can_accept_or_decline_knocks {
                        return filter_break();
                    }

                    filter_continue()
                }

                // A member has joined one way or another.
                MembershipChange::Joined
                | MembershipChange::Invited
                | MembershipChange::InvitationAccepted
                | MembershipChange::KnockAccepted => {
                    // This member _is_ the current user, not someone else! This
                    // is a valid state event:
                    //
                    // - the user is joining a room (for the first time or
                    //   again): we want a `LatestEventValue` to get a first
                    //   value!
                    // - the user is being invited: we want a `LatestEventValue`
                    //   to represent the invitation!
                    if member.state_key.deref() == own_user_id {
                        filter_break()
                    } else {
                        filter_continue()
                    }
                }

                _ => filter_continue(),
            }
        }

        // `org.matrix.msc3672.beacon_info`
        //
        // Both the start (`is_live() == true`) and stop (`is_live() == false`)
        // events are suitable, so that the item stays visible in the room
        // summary even after the sharing session ends.
        AnySyncStateEvent::BeaconInfo(SyncStateEvent::Original(_)) => filter_break(),

        _ => filter_continue(),
    }
}

#[cfg(test)]
mod filter_tests {
    use std::ops::Not;

    use assert_matches::assert_matches;
    use matrix_sdk_test::event_factory::{EventFactory, PreviousMembership};
    use ruma::{
        event_id,
        events::{
            room::{member::MembershipState, message::RoomMessageEventContent},
            rtc::notification::NotificationType,
        },
        owned_event_id, owned_user_id, user_id,
    };

    use super::{ControlFlow, FilterContinue, filter_timeline_event};

    macro_rules! assert_latest_event_content {
        ( event | $event_factory:ident | $event_builder:block
          is a candidate ) => {
            assert_latest_event_content!(@_ | $event_factory | $event_builder, ControlFlow::Break(_));
        };

        ( event | $event_factory:ident | $event_builder:block
          is not a candidate ) => {
            assert_latest_event_content!(@_ | $event_factory | $event_builder, ControlFlow::Continue(_));
        };

        ( @_ | $event_factory:ident | $event_builder:block, $expect:pat) => {
            let user_id = user_id!("@mnt_io:matrix.org");
            let event_factory = EventFactory::new().sender(user_id);
            let event = {
                let $event_factory = event_factory;
                $event_builder
            };

            assert_matches!(
                filter_timeline_event(&event, None, user_id!("@mnt_io:matrix.org"), None),
                $expect
            );
        };
    }

    #[test]
    fn test_room_message() {
        assert_latest_event_content!(
            event | event_factory | { event_factory.text_msg("hello").into_event() }
            is a candidate
        );
    }

    #[test]
    fn test_room_message_replacement() {
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id);
        let event_id = event_id!("$ev0");
        let event = event_factory
            .text_msg("bonjour")
            .edit(event_id, RoomMessageEventContent::text_plain("hello").into())
            .into_event();

        assert_matches!(filter_timeline_event(&event, None, user_id, None), ControlFlow::Continue(FilterContinue { current_value_must_be_erased, edited_event_id }) => {
                    assert!(current_value_must_be_erased.not());
                    assert_eq!(edited_event_id, Some(event_id.to_owned()));
                }
        );
    }

    #[test]
    fn test_redaction() {
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id);
        let event_id = event_id!("$ev0");
        let event = event_factory.redaction(event_id).into_event();

        // `current_value_event_id` is `None`, it cannot be used to decide
        // whether the current value must be erased.
        {
            let current_value_event_id = None;

            assert_matches!(
                filter_timeline_event(&event, current_value_event_id, user_id, None),
                ControlFlow::Continue(FilterContinue { current_value_must_be_erased, edited_event_id }) => {
                    assert!(current_value_must_be_erased.not());
                    assert!(edited_event_id.is_none());
                }
            );
        }

        // `current_value_event_id` is `Some(_)`, but the redaction event
        // doesn't target this event ID.
        {
            let current_value_event_id = Some(owned_event_id!("$ev1"));

            assert_matches!(
                filter_timeline_event(&event, current_value_event_id.as_ref(), user_id, None),
                ControlFlow::Continue(FilterContinue { current_value_must_be_erased, edited_event_id }) => {
                    assert!(current_value_must_be_erased.not());
                    assert!(edited_event_id.is_none());
                }
            );
        }

        // `current_value_event_id` is `Some(_)`, and the redaction event does
        // target this event ID: great, the current value must be erased!
        {
            let current_value_event_id = Some(event_id.to_owned());

            assert_matches!(
                filter_timeline_event(&event, current_value_event_id.as_ref(), user_id, None),
                ControlFlow::Continue(FilterContinue { current_value_must_be_erased, edited_event_id }) => {
                    assert!(current_value_must_be_erased);
                    assert!(edited_event_id.is_none());
                }
            );
        }
    }

    #[test]
    fn test_redacted() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .redacted(
                        user_id!("@mnt_io:matrix.org"),
                        ruma::events::room::message::RedactedRoomMessageEventContent::new(),
                    )
                    .event_id(event_id!("$ev0"))
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_redacted_current_value() {
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_id = event_id!("$ev0");
        let event = EventFactory::new()
            .sender(user_id)
            .room(ruma::room_id!("!r0"))
            .redacted(user_id, ruma::events::room::message::RedactedRoomMessageEventContent::new())
            .event_id(event_id)
            .into_event();

        for (current, erased) in [(Some(event_id.to_owned()), true), (Some(event_id!("$ev1").to_owned()), false), (None, false)] {
            assert_matches!(
                filter_timeline_event(&event, current.as_ref(), user_id, None),
                ControlFlow::Continue(FilterContinue { current_value_must_be_erased, .. }) => {
                    assert_eq!(current_value_must_be_erased, erased);
                }
            );
        }
    }

    #[test]
    fn test_poll() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .poll_start("the people need to know", "comté > gruyère", vec!["yes", "oui"])
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_call_invite() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .call_invite(
                        ruma::OwnedVoipId::from("vvooiipp".to_owned()),
                        ruma::UInt::from(1234u32),
                        ruma::events::call::SessionDescription::new(
                            "type".to_owned(),
                            "sdp".to_owned(),
                        ),
                        ruma::VoipVersionId::V1,
                    )
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_rtc_notification() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                     .rtc_notification(
                        NotificationType::Ring,
                    )
                    .mentions(vec![owned_user_id!("@alice:server.name")])
                    .relates_to_membership_state_event(ruma::OwnedEventId::try_from("$abc:server.name").unwrap())
                    .lifetime(60)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_sticker() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .sticker(
                        "wink wink",
                        ruma::events::room::ImageInfo::new(),
                        ruma::OwnedMxcUri::from("mxc://foo/bar"),
                    )
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_encrypted_room_message() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .event(ruma::events::room::encrypted::RoomEncryptedEventContent::new(
                        ruma::events::room::encrypted::EncryptedEventScheme::MegolmV1AesSha2(
                            ruma::events::room::encrypted::MegolmV1AesSha2ContentInit {
                                ciphertext: "cipher".to_owned(),
                                sender_key: "sender_key".to_owned(),
                                device_id: "device_id".into(),
                                session_id: "session_id".to_owned(),
                            }
                            .into(),
                        ),
                        None,
                    ))
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_reaction() {
        // Take a random message-like event.
        assert_latest_event_content!(
            event | event_factory | { event_factory.reaction(event_id!("$ev0"), "+1").into_event() }
            is not a candidate
        );
    }

    #[test]
    fn test_state_event() {
        assert_latest_event_content!(
            event | event_factory | { event_factory.room_topic("new room topic").into_event() }
            is not a candidate
        );
    }

    #[test]
    fn test_knocked_without_power_levels() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@other_mnt_io:server.name"))
                    .membership(MembershipState::Knock)
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_knocked_with_power_levels() {
        use ruma::{
            events::room::power_levels::{RoomPowerLevels, RoomPowerLevelsSource},
            room_version_rules::AuthorizationRules,
        };

        let user_id = user_id!("@mnt_io:matrix.org");
        let other_user_id = user_id!("@other_mnt_io:server.name");
        let event_factory = EventFactory::new().sender(user_id);
        let event =
            event_factory.member(other_user_id).membership(MembershipState::Knock).into_event();

        let mut room_power_levels =
            RoomPowerLevels::new(RoomPowerLevelsSource::None, &AuthorizationRules::V1, []);
        room_power_levels.users.insert(user_id.to_owned(), 5.into());
        room_power_levels.users.insert(other_user_id.to_owned(), 4.into());

        // Cannot accept. Cannot decline.
        {
            room_power_levels.invite = 10.into();
            room_power_levels.kick = 10.into();
            assert!(
                filter_timeline_event(&event, None, user_id, Some(&room_power_levels))
                    .is_continue(),
                "cannot accept, cannot decline",
            );
        }

        // Can accept. Cannot decline.
        {
            room_power_levels.invite = 0.into();
            room_power_levels.kick = 10.into();
            assert!(
                filter_timeline_event(&event, None, user_id, Some(&room_power_levels)).is_break(),
                "can accept, cannot decline",
            );
        }

        // Cannot accept. Can decline.
        {
            room_power_levels.invite = 10.into();
            room_power_levels.kick = 0.into();
            assert!(
                filter_timeline_event(&event, None, user_id, Some(&room_power_levels)).is_break(),
                "cannot accept, can decline",
            );
        }

        // Can accept. Can decline.
        {
            room_power_levels.invite = 0.into();
            room_power_levels.kick = 0.into();
            assert!(
                filter_timeline_event(&event, None, user_id, Some(&room_power_levels)).is_break(),
                "can accept, can decline",
            );
        }

        // Cannot accept. Can decline. But with an other user ID with at least
        // the same levels, i.e. the current user cannot kick another user with
        // the same or higher levels.
        {
            room_power_levels.users.insert(user_id.to_owned(), 5.into());
            room_power_levels.users.insert(other_user_id.to_owned(), 5.into());

            room_power_levels.invite = 10.into();
            room_power_levels.kick = 0.into();

            assert!(
                filter_timeline_event(&event, None, user_id, Some(&room_power_levels))
                    .is_continue(),
                "cannot accept, can decline, at least same user levels",
            );
        }
    }

    #[test]
    fn test_knock_accepted() {
        // The current user was knocking and now is invited.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Invite)
                    .previous(MembershipState::Knock)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_knock_accepted_from_someone_else() {
        // The current user sees an accepted knock but for someone else.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@other_mnt_io:server.name"))
                    .membership(MembershipState::Invite)
                    .previous(MembershipState::Knock)
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_joined() {
        // The current user is joining the room.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Join)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_joined_from_left() {
        // The current user was left and now joins again.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Join)
                    .previous(MembershipState::Leave)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_joined_for_someone_else() {
        use ruma::events::room::member::MembershipState;

        // The current user sees a join but for someone else.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@other_mnt_io:server.name"))
                    .membership(MembershipState::Join)
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_invited() {
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Invite)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_invited_from_left() {
        // The current user was left and now is invited again.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Invite)
                    .previous(MembershipState::Leave)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_invited_for_someone_else() {
        // The current user sees an invite but for someone else.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@other_mnt_io:server.name"))
                    .membership(MembershipState::Invite)
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_invitation_accepted() {
        // The current user was invited and now is joined.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Join)
                    .previous(MembershipState::Invite)
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_invitation_accepted_from_someone_else() {
        // The current user sees an accepted invitation but for someone else.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@other_mnt_io:server.name"))
                    .membership(MembershipState::Join)
                    .previous(MembershipState::Invite)
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_profile_changed() {
        // The current user has a new display name.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .member(user_id!("@mnt_io:matrix.org"))
                    .membership(MembershipState::Join)
                    .previous(PreviousMembership::new(MembershipState::Join).display_name("Coucou"))
                    .into_event()
            }
            is not a candidate
        );
    }

    #[test]
    fn test_beacon_info_live() {
        use std::time::Duration;

        // A live beacon_info (start of location sharing) is a candidate.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .beacon_info(None, Duration::from_secs(60), true, None)
                    .state_key(user_id!("@mnt_io:matrix.org"))
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_beacon_info_stopped() {
        use std::time::Duration;

        // A non-live beacon_info (stop event) is still a candidate — the item
        // should remain visible in the room summary after the session ends.
        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .beacon_info(None, Duration::from_secs(60), false, None)
                    .state_key(user_id!("@mnt_io:matrix.org"))
                    .into_event()
            }
            is a candidate
        );
    }

    #[test]
    fn test_room_message_verification_request() {
        use ruma::{OwnedDeviceId, events::room::message};

        assert_latest_event_content!(
            event | event_factory | {
                event_factory
                    .event(RoomMessageEventContent::new(message::MessageType::VerificationRequest(
                        message::KeyVerificationRequestEventContent::new(
                            "body".to_owned(),
                            vec![],
                            OwnedDeviceId::from("device_id"),
                            owned_user_id!("@user:server.name"),
                        ),
                    )))
                    .into_event()
            }
            is not a candidate
        );
    }
}

#[cfg(test)]
mod buffer_of_values_for_local_event_tests {
    use assert_matches::assert_matches;
    use ruma::{
        OwnedTransactionId,
        events::{AnyMessageLikeEventContent, room::message::RoomMessageEventContent},
        owned_event_id,
        serde::Raw,
    };
    use serde_json::json;

    use super::{
        super::{super::local_room_message, RemoteLatestEventValue},
        BufferOfValuesForLocalEvents, LatestEventValue, LocalLatestEventValue,
    };

    fn remote_room_message(body: &str) -> RemoteLatestEventValue {
        RemoteLatestEventValue::from_plaintext(
            Raw::from_json_string(
                json!({
                    "content": RoomMessageEventContent::text_plain(body),
                    "type": "m.room.message",
                    "event_id": "$ev0",
                    "origin_server_ts": 42,
                    "sender": "@mnt_io:matrix.org",
                })
                .to_string(),
            )
            .unwrap(),
        )
    }

    #[test]
    fn test_last() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        assert!(buffer.last().is_none());

        let transaction_id = OwnedTransactionId::from("txnid");
        buffer.push(
            transaction_id.clone(),
            LatestEventValue::LocalIsSending(local_room_message("tome")),
        );

        assert_matches!(
            buffer.last(),
            Some((expected_transaction_id, LatestEventValue::LocalIsSending(_))) => {
                assert_eq!(expected_transaction_id, &transaction_id);
            }
        );
    }

    #[test]
    fn test_position() {
        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id = OwnedTransactionId::from("txnid");

        assert!(buffer.position(&transaction_id).is_none());

        buffer.push(
            transaction_id.clone(),
            LatestEventValue::LocalIsSending(local_room_message("raclette")),
        );
        buffer.push(
            OwnedTransactionId::from("othertxnid"),
            LatestEventValue::LocalIsSending(local_room_message("tome")),
        );

        assert_eq!(buffer.position(&transaction_id), Some(0));
    }

    #[test]
    #[should_panic]
    fn test_push_none() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(OwnedTransactionId::from("txnid"), LatestEventValue::None);
    }

    #[test]
    #[should_panic]
    fn test_push_remote() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(
            OwnedTransactionId::from("txnid"),
            LatestEventValue::Remote(remote_room_message("tome")),
        );
    }

    #[test]
    fn test_push_local() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(
            OwnedTransactionId::from("txnid0"),
            LatestEventValue::LocalIsSending(local_room_message("tome")),
        );
        buffer.push(
            OwnedTransactionId::from("txnid1"),
            LatestEventValue::LocalCannotBeSent(local_room_message("raclette")),
        );
        buffer.push(
            OwnedTransactionId::from("txnid1"),
            LatestEventValue::LocalHasBeenSent {
                event_id: owned_event_id!("$ev0"),
                value: local_room_message("raclette"),
            },
        );

        // no panic.
    }

    #[test]
    #[should_panic]
    fn test_replace_content_on_remote() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(
            OwnedTransactionId::from("txnid"),
            LatestEventValue::Remote(remote_room_message("gruyère")),
        );

        let LocalLatestEventValue { content: new_content, .. } = local_room_message("comté");

        buffer.replace_content(0, new_content);
    }

    #[test]
    #[should_panic]
    fn test_replace_content_on_local_has_been_sent() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(
            OwnedTransactionId::from("txnid"),
            LatestEventValue::LocalHasBeenSent {
                event_id: owned_event_id!("$ev0"),
                value: local_room_message("gruyère"),
            },
        );

        let LocalLatestEventValue { content: new_content, .. } = local_room_message("comté");

        buffer.replace_content(0, new_content);
    }

    #[test]
    fn test_replace_content_on_local_is_sending() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        let transaction_id = OwnedTransactionId::from("txnid0");
        buffer.push(
            transaction_id.clone(),
            LatestEventValue::LocalIsSending(local_room_message("gruyère")),
        );

        let LocalLatestEventValue { content: new_content, .. } = local_room_message("comté");

        buffer.replace_content(0, new_content);

        assert_matches!(
            buffer.last(),
            Some((expected_transaction_id, LatestEventValue::LocalIsSending(local_event))) => {
                assert_eq!(expected_transaction_id, &transaction_id);
                assert_matches!(
                    local_event.content.deserialize().unwrap(),
                    AnyMessageLikeEventContent::RoomMessage(content) => {
                        assert_eq!(content.body(), "comté");
                    }
                );
            }
        );
    }

    #[test]
    fn test_replace_content_on_local_cannot_be_sent() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        let transaction_id = OwnedTransactionId::from("txnid0");
        buffer.push(
            transaction_id.clone(),
            LatestEventValue::LocalCannotBeSent(local_room_message("gruyère")),
        );

        let LocalLatestEventValue { content: new_content, .. } = local_room_message("comté");

        buffer.replace_content(0, new_content);

        assert_matches!(
            buffer.last(),
            Some((expected_transaction_id, LatestEventValue::LocalCannotBeSent(local_event))) => {
                assert_eq!(expected_transaction_id, &transaction_id);
                assert_matches!(
                    local_event.content.deserialize().unwrap(),
                    AnyMessageLikeEventContent::RoomMessage(content) => {
                        assert_eq!(content.body(), "comté");
                    }
                );
            }
        );
    }

    #[test]
    fn test_remove() {
        let mut buffer = BufferOfValuesForLocalEvents::new();

        buffer.push(
            OwnedTransactionId::from("txnid"),
            LatestEventValue::LocalIsSending(local_room_message("gryuère")),
        );

        assert!(buffer.last().is_some());

        buffer.remove(0);

        assert!(buffer.last().is_none());
    }

    // Not as in the upstream SDK, see `mark_cannot_be_sent`.
    #[test]
    fn test_only_the_one_that_fails_or_is_tried_again_is_marked() {
        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_ids = ["txnid0", "txnid1", "txnid2"].map(OwnedTransactionId::from);
        for transaction_id in &transaction_ids {
            buffer.push(
                transaction_id.clone(),
                LatestEventValue::LocalIsSending(local_room_message("gruyère")),
            );
        }

        buffer.mark_cannot_be_sent(&transaction_ids[0]);
        buffer.mark_cannot_be_sent(&transaction_ids[1]);
        assert_eq!(buffer.buffer.len(), 3);
        assert_matches!(buffer.buffer[0].1, LatestEventValue::LocalCannotBeSent(_));
        assert_matches!(buffer.buffer[1].1, LatestEventValue::LocalCannotBeSent(_));
        assert_matches!(buffer.buffer[2].1, LatestEventValue::LocalIsSending(_));

        buffer.mark_is_sending(&transaction_ids[0]);
        assert_eq!(buffer.buffer.len(), 3);
        assert_matches!(buffer.buffer[0].1, LatestEventValue::LocalIsSending(_));
        assert_matches!(buffer.buffer[1].1, LatestEventValue::LocalCannotBeSent(_));
        assert_matches!(buffer.buffer[2].1, LatestEventValue::LocalIsSending(_));
    }
}

#[cfg(all(not(target_family = "wasm"), test))]
mod builder_tests {
    use std::sync::Arc;

    use assert_matches::assert_matches;
    use matrix_sdk_base::{
        RoomState,
        cross_process_lock::CrossProcessLockConfig,
        deserialized_responses::TimelineEventKind,
        event_cache::store::{EventCacheStore, MemoryStore},
        linked_chunk::{ChunkIdentifier, LinkedChunkId, Position, Update},
        store::{ChildTransactionId, SerializableEventContent, StoreConfig},
    };
    use matrix_sdk_test::{async_test, event_factory::EventFactory};
    use ruma::{
        EventId, MilliSecondsSinceUnixEpoch, OwnedRoomId, OwnedTransactionId, event_id,
        events::{
            AnyMessageLikeEventContent, AnySyncMessageLikeEvent, AnySyncTimelineEvent,
            SyncMessageLikeEvent, reaction::ReactionEventContent, relation::Annotation,
            room::message::{ReplacementMetadata, RoomMessageEventContent},
        },
        owned_event_id, owned_room_id, room_id,
        serde::Raw,
        uint, user_id,
    };
    use serde_json::json;

    use super::{
        super::RemoteLatestEventValue, BufferOfValuesForLocalEvents, Builder, LatestEventValue,
        MAX_STORED_CHUNKS_TO_SCAN, RoomEventCache, RoomSendQueueUpdate,
    };
    use crate::{
        Client, Error,
        send_queue::{AbstractProgress, LocalEcho, LocalEchoContent, RoomSendQueue, SendHandle},
        test_utils::client::MockClientBuilder,
    };

    macro_rules! assert_remote_value_matches_room_message_with_body {
        ( $latest_event_value:expr => with body = $body:expr ) => {{
            let latest_event_value = $latest_event_value;

            assert_matches!(
                latest_event_value,
                Some(LatestEventValue::Remote(RemoteLatestEventValue { kind: TimelineEventKind::PlainText { event: ref event }, .. })) => {
                    assert_matches!(
                        event.deserialize().unwrap(),
                        AnySyncTimelineEvent::MessageLike(
                            AnySyncMessageLikeEvent::RoomMessage(
                                SyncMessageLikeEvent::Original(message_content)
                            )
                        ) => {
                            assert_eq!(message_content.content.body(), $body);
                        }
                    );

                    latest_event_value.unwrap()
                }
            )
        }};
    }

    macro_rules! assert_local_value_matches_room_message_with_body {
        ( $latest_event_value:expr, $pattern:path => with body = $body:expr ) => {{
            let latest_event_value = $latest_event_value;

            assert_matches!(
                latest_event_value,
                Some( $pattern (ref local_event)) => {
                    assert_matches!(
                        local_event.content.deserialize().unwrap(),
                        AnyMessageLikeEventContent::RoomMessage(message_content) => {
                            assert_eq!(message_content.body(), $body);
                        }
                    );

                    latest_event_value.unwrap()
                }
            )
        }};

        ( $latest_event_value:expr, $pattern:path {
            $local_value:ident with body = $body:expr
            $( , $field:ident => $more:block )*
        } ) => {{
            let latest_event_value = $latest_event_value;

            assert_matches!(
                latest_event_value,
                Some( $pattern { ref $local_value, $( ref $field, )* .. }) => {
                    assert_matches!(
                        $local_value .content.deserialize().unwrap(),
                        AnyMessageLikeEventContent::RoomMessage(message_content) => {
                            assert_eq!(message_content.body(), $body);

                            $({
                                let $field = $field;
                                $more
                            })*
                        }
                    );

                    latest_event_value.unwrap()
                }
            )
        }};
    }

    fn remote_room_message(event_id: &EventId, body: &str) -> RemoteLatestEventValue {
        RemoteLatestEventValue::from_plaintext(
            Raw::from_json_string(
                json!({
                    "content": RoomMessageEventContent::text_plain(body),
                    "type": "m.room.message",
                    "event_id": event_id,
                    "origin_server_ts": 42,
                    "sender": "@mnt_io:matrix.org",
                })
                .to_string(),
            )
            .unwrap(),
        )
    }

    #[async_test]
    async fn test_remote_is_scanning_event_backwards_from_event_cache() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");
        let event_id_2 = event_id!("$ev2");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a latest event candidate
                            event_factory.text_msg("hello").event_id(event_id_0).into(),
                            // a latest event candidate
                            event_factory.text_msg("world").event_id(event_id_1).into(),
                            // not a latest event candidate
                            event_factory.room_topic("new room topic").event_id(event_id_2).into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_1` because `event_id_2` isn't a candidate, and
            // `event_id_0` hasn't been read yet (because events are read
            // backwards).
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "world"
        );
    }

    #[async_test]
    async fn test_remote_without_a_candidate() {
        let user_id = user_id!("@mnt_io:matrix.org");
        let room_id = room_id!("!r0");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a non-suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event_factory.room_topic("new room topic").into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        let room = client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Check initial state.
        let current_value = {
            let value = room.latest_event();

            assert_matches!(value, LatestEventValue::None);

            value
        };

        // Compute a new remote value: not able to find a relevant candidate.
        //
        // No candidate is found, so it's just `None` here.
        assert_matches!(
            Builder::new_remote(
                &room_event_cache,
                current_value,
                user_id,
                None,
                MAX_STORED_CHUNKS_TO_SCAN
            )
            .await
            .0,
            None
        );
    }

    #[async_test]
    async fn test_remote_with_a_candidate() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            event_factory.text_msg("hello").event_id(event_id!("$ev0")).into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        let room = client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Check initial state.
        let current_value = {
            let value = room.latest_event();

            assert_matches!(value, LatestEventValue::None);

            value
        };

        // Compute a new remote value: will be able to find a relevant
        // candidate.
        //
        // A candidate is found, so it's a `Some(LatestEventValue::Remote)` that
        // is returned! Let's check the event.
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_remote(&room_event_cache, current_value, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "hello"
        );
    }

    #[async_test]
    async fn test_remote_without_a_candidate_but_with_an_existing_latest_event_value() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a non-suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![event_factory.room_topic("new room topic").into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Initial state.
        let current_value =
            LatestEventValue::Remote(remote_room_message(event_id!("$ev0"), "hello"));

        // Compute a new remote value: with no candidate.
        //
        // No candidate is found, so it's just a `None` here.
        assert_matches!(
            Builder::new_remote(
                &room_event_cache,
                current_value,
                user_id,
                None,
                MAX_STORED_CHUNKS_TO_SCAN
            )
            .await
            .0,
            None
        );
    }

    #[async_test]
    async fn test_remote_without_a_candidate_but_with_an_erasable_existing_latest_event_value() {
        let room_id = room_id!("!r0");
        let event_id = event_id!("$ev0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a non-suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![event_factory.redaction(event_id).into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Initial state.
        let current_value = LatestEventValue::Remote(remote_room_message(event_id, "hello"));

        // Compute a new remote value: with no candidate, but it's a
        // `m.room.redaction` that erases `current_value`!
        //
        // No candidate is found, so it SHOULD BE a `None`, but since we found a
        // `m.room.redaction` targeting our `current_value`, it MUST BE a
        // `Some(LatestEventValue::None)` to erase it.
        assert_matches!(
            Builder::new_remote(
                &room_event_cache,
                current_value,
                user_id,
                None,
                MAX_STORED_CHUNKS_TO_SCAN
            )
            .await
            .0,
            Some(LatestEventValue::None)
        );
    }

    #[async_test]
    async fn test_remote_with_a_candidate_and_an_erasable_existing_latest_event_value() {
        let room_id = room_id!("!r0");
        let event_id = event_id!("$ev0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a non-suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![
                            event_factory.redaction(event_id).into(),
                            event_factory.text_msg("world").into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Initial state.
        let current_value = LatestEventValue::Remote(remote_room_message(event_id, "hello"));

        // Compute a new remote value: with a candidate, and a
        // `m.room.redaction` that erases `current_value`!
        //
        // A candidate is found, so it MUST BE a
        // `Some(LatestEventValue::Remote(_))`, whatever the `current_value` is.
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_remote(&room_event_cache, current_value, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "world"
        );
    }

    #[async_test]
    async fn test_remote_when_room_has_been_emptied() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(room_id);

        // Insert a suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            event_factory.text_msg("hello").event_id(event_id!("$ev0")).into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        let room = client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // Check initial state.
        let current_value = {
            let value = room.latest_event();

            assert_matches!(value, LatestEventValue::None);

            value
        };

        // Compute a new remote value: will be able to find a relevant
        // candidate.
        let current_value = assert_remote_value_matches_room_message_with_body!(
            Builder::new_remote(&room_event_cache, current_value, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "hello"
        );

        // Now, let's clear all rooms.
        event_cache.clear_all_rooms().await.unwrap();

        // The latest event has been erased!
        assert_matches!(
            Builder::new_remote(
                &room_event_cache,
                current_value,
                user_id,
                None,
                MAX_STORED_CHUNKS_TO_SCAN
            )
            .await
            .0,
            Some(LatestEventValue::None)
        );
    }

    #[async_test]
    async fn test_remote_edit() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a text message
                            event_factory.text_msg("hello").event_id(event_id_0).into(),
                            // a replacement of the previous message
                            event_factory
                                .text_msg("* goodbye")
                                .event_id(event_id_1)
                                .edit(
                                    event_id_0,
                                    RoomMessageEventContent::text_plain("goodbye").into(),
                                )
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_1` because it edits `event_id_0` which is a candidate.
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "* goodbye"
        );
    }

    /// Not part of the upstream SDK.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_remote_edit_that_stands_before_its_event() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a replacement of the next message
                            event_factory
                                .text_msg("* goodbye")
                                .event_id(event_id_1)
                                .edit(
                                    event_id_0,
                                    RoomMessageEventContent::text_plain("goodbye").into(),
                                )
                                .into(),
                            // a text message
                            event_factory.text_msg("hello").event_id(event_id_0).into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // The server can turn them around. The open chat shows the edit all the same.
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "* goodbye"
        );
    }

    #[async_test]
    async fn test_remote_edit_invalid_edit() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a text message
                            event_factory
                                .text_msg("hello")
                                .sender(user_id!("@alice:example.org"))
                                .event_id(event_id_0)
                                .into(),
                            // a replacement of the previous message
                            event_factory
                                .text_msg("* goodbye")
                                .event_id(event_id_1)
                                .sender(user_id!("@malory:example.org"))
                                .edit(
                                    event_id_0,
                                    RoomMessageEventContent::text_plain("goodbye").into(),
                                )
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_0` because the edit `event_id_1` is invalid.
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "hello"
        );
    }

    #[async_test]
    async fn test_remote_double_edit() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");
        let event_id_2 = event_id!("$ev2");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a text message
                            event_factory.text_msg("hello").event_id(event_id_0).into(),
                            // a replacement of the previous message
                            event_factory
                                .text_msg("* goodbye")
                                .event_id(event_id_1)
                                .edit(
                                    event_id_0,
                                    RoomMessageEventContent::text_plain("goodbye").into(),
                                )
                                .into(),
                            // another replacement of the first message
                            event_factory
                                .text_msg("* err, hello")
                                .event_id(event_id_2)
                                .edit(
                                    event_id_0,
                                    RoomMessageEventContent::text_plain("err, hello").into(),
                                )
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_1` because `event_id_2` isn't a candidate, and
            // `event_id_0` hasn't been read yet (because events are read
            // backwards).
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "* err, hello"
        );
    }

    #[async_test]
    async fn test_remote_latest_edit_targets_older_event() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");
        let event_id_2 = event_id!("$ev2");
        let event_id_3 = event_id!("$ev3");
        let event_id_4 = event_id!("$ev4");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a text message
                            event_factory.text_msg("A").event_id(event_id_0).into(),
                            // another text message
                            event_factory.text_msg("B").event_id(event_id_1).into(),
                            // and a third text message
                            event_factory.text_msg("C").event_id(event_id_2).into(),
                            // a replacement of the last message
                            event_factory
                                .text_msg("* D")
                                .event_id(event_id_3)
                                .edit(event_id_2, RoomMessageEventContent::text_plain("D").into())
                                .into(),
                            // another replacement but this time for the first message
                            event_factory
                                .text_msg("* X")
                                .event_id(event_id_4)
                                .edit(event_id_0, RoomMessageEventContent::text_plain("X").into())
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_3` because `event_id_4` edits an older event.
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "* D"
        );
    }

    #[async_test]
    async fn test_remote_latest_edit_preceded_by_unrelated_event() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");
        let event_id_2 = event_id!("$ev2");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a text message
                            event_factory.text_msg("A").event_id(event_id_0).into(),
                            // a replacement of another event
                            event_factory
                                .text_msg("* B")
                                .event_id(event_id_1)
                                .edit(event_id_2, RoomMessageEventContent::text_plain("B").into())
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        assert_remote_value_matches_room_message_with_body!(
            // We get `event_id_0` because `event_id_1` edits an event that is unknown.
            Builder::new_remote(&room_event_cache, LatestEventValue::None, user_id, None, MAX_STORED_CHUNKS_TO_SCAN).await.0 => with body = "A"
        );
    }

    #[async_test]
    async fn test_remote_latest_edit_without_previous_events() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // a replacement of an unknown event
                            event_factory
                                .text_msg("* B")
                                .event_id(event_id_0)
                                .edit(event_id_1, RoomMessageEventContent::text_plain("B").into())
                                .into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        // We get no latest event value because no candidate event is known.
        assert!(
            Builder::new_remote(
                &room_event_cache,
                LatestEventValue::None,
                user_id,
                None,
                MAX_STORED_CHUNKS_TO_SCAN
            )
            .await
            .0
            .is_none()
        );
    }

    async fn local_prelude() -> (Client, OwnedRoomId, RoomSendQueue, RoomEventCache) {
        let room_id = owned_room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");

        let event_factory = EventFactory::new().sender(user_id).room(&room_id);

        // Insert a non-suitable candidate.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(&room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event_factory.room_topic("new room topic").into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        client.base_client().get_or_create_room(&room_id, RoomState::Joined);
        let room = client.get_room(&room_id).unwrap();

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(&room_id).await.unwrap();

        let send_queue = client.send_queue();
        let room_send_queue = send_queue.for_room(room);

        (client, room_id, room_send_queue, room_event_cache)
    }

    fn new_local_echo_content(
        room_send_queue: &RoomSendQueue,
        transaction_id: &OwnedTransactionId,
        body: &str,
    ) -> LocalEchoContent {
        LocalEchoContent::Event {
            serialized_event: SerializableEventContent::new(
                &AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent::text_plain(body)),
            )
            .unwrap(),
            send_handle: SendHandle::new(
                room_send_queue.clone(),
                transaction_id.clone(),
                MilliSecondsSinceUnixEpoch::now(),
            ),
            send_error: None,
        }
    }

    #[async_test]
    async fn test_local_new_local_event_with_content_of_kind_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();

        // Receiving one `NewLocalEvent`.
        let previous_value = {
            let transaction_id = OwnedTransactionId::from("txnid0");
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho { transaction_id, content });

            // The `LatestEventValue` matches the new local event.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            )
        };

        // Receiving another `NewLocalEvent`, ensuring it's pushed back in the
        // buffer.
        {
            let transaction_id = OwnedTransactionId::from("txnid1");
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "B");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho { transaction_id, content });

            // The `LatestEventValue` matches the new local event.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );
        }

        assert_eq!(buffer.buffer.len(), 2);
    }

    #[async_test]
    async fn test_local_new_local_event_with_content_of_kind_event_when_previous_local_event_cannot_be_sent()
     {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();

        // Receiving one `NewLocalEvent`.
        let (transaction_id_0, previous_value) = {
            let transaction_id = OwnedTransactionId::from("txnid0");
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // The `LatestEventValue` matches the new local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            (transaction_id, value)
        };

        // Receiving a `SendError` targeting the first event. The
        // `LatestEventValue` must change to indicate it “cannot be sent”,
        // because the error is unrecoverable.
        let previous_value = {
            let update = RoomSendQueueUpdate::SendError {
                transaction_id: transaction_id_0.clone(),
                error: Arc::new(Error::UnknownError("oopsy".to_owned().into())),
                is_recoverable: false,
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but it's marked as “cannot be sent”.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalCannotBeSent => with body = "A"
            );

            assert_eq!(buffer.buffer.len(), 1);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalCannotBeSent(_));

            value
        };

        // Receiving another `NewLocalEvent`, ensuring it's pushed back in the
        // buffer. Not as in the upstream SDK: it's being sent, whatever became of
        // the previous one.
        {
            let transaction_id = OwnedTransactionId::from("txnid1");
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "B");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho { transaction_id, content });

            // The `LatestEventValue` matches the new local event.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );
        }

        assert_eq!(buffer.buffer.len(), 2);
        assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalCannotBeSent(_));
        assert_matches!(&buffer.buffer[1].1, LatestEventValue::LocalIsSending(_));
    }

    #[async_test]
    async fn test_local_new_local_event_with_content_of_kind_react() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();

        // Receiving one `NewLocalEvent` with content of kind event.
        let (transaction_id_0, previous_value) = {
            let transaction_id = OwnedTransactionId::from("txnid0");
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // The `LatestEventValue` matches the new local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            (transaction_id, value)
        };

        // Receiving one `NewLocalEvent` with content of kind react! This time,
        // it is ignored.
        {
            let transaction_id = OwnedTransactionId::from("txnid1");
            let content = LocalEchoContent::React {
                key: "<< 1".to_owned(),
                send_handle: SendHandle::new(
                    room_send_queue.clone(),
                    ChildTransactionId::new().into(),
                    MilliSecondsSinceUnixEpoch::now(),
                ),
                applies_to: transaction_id_0,
            };

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho { transaction_id, content });

            // The `LatestEventValue` matches the previous local event.
            assert_matches!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    previous_value,
                    user_id,
                    None
                )
                .await,
                None
            )
        }

        assert_eq!(buffer.buffer.len(), 1);
    }

    #[async_test]
    async fn test_local_cancelled_local_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");
        let transaction_id_2 = OwnedTransactionId::from("txnid2");

        // Receiving three `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in
                [(&transaction_id_0, "A"), (&transaction_id_1, "B"), (&transaction_id_2, "C")]
            {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 3);

            value.unwrap()
        };

        // Receiving a `CancelledLocalEvent` targeting the second event. The
        // `LatestEventValue` must not change.
        let previous_value = {
            let update = RoomSendQueueUpdate::CancelledLocalEvent {
                transaction_id: transaction_id_1.clone(),
            };

            // The `LatestEventValue` hasn't changed, it still matches the
            // latest local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "C"
            );

            assert_eq!(buffer.buffer.len(), 2);

            value
        };

        // Receiving a `CancelledLocalEvent` targeting the second (so the last)
        // event. The `LatestEventValue` must point to the first local event.
        let previous_value = {
            let update = RoomSendQueueUpdate::CancelledLocalEvent {
                transaction_id: transaction_id_2.clone(),
            };

            // The `LatestEventValue` has changed, it matches the previous (so
            // the first) local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            assert_eq!(buffer.buffer.len(), 1);

            value
        };

        // Receiving a `CancelledLocalEvent` targeting the first (so the last)
        // event. The `LatestEventValue` cannot be computed from the send queue
        // and will fallback to the event cache. The event cache is empty in
        // this case, so we get nothing.
        {
            let update =
                RoomSendQueueUpdate::CancelledLocalEvent { transaction_id: transaction_id_0 };

            // The `LatestEventValue` has changed, it's empty!
            assert_matches!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    previous_value,
                    user_id,
                    None
                )
                .await,
                Some(LatestEventValue::None)
            );

            assert!(buffer.buffer.is_empty());
        }
    }

    #[async_test]
    async fn test_local_sent_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");

        // Receiving two `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in [(&transaction_id_0, "A"), (&transaction_id_1, "B")] {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 2);

            value.unwrap()
        };

        // Receiving a `SentEvent` targeting the first event. The
        // `LatestEventValue` must not change.
        let previous_value = {
            let update = RoomSendQueueUpdate::SentEvent {
                transaction_id: transaction_id_0.clone(),
                event_id: owned_event_id!("$ev0"),
            };

            // The `LatestEventValue` hasn't changed, it still matches the
            // latest local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 1);

            value
        };

        // Receiving a `SentEvent` targeting the first event. The
        // `LatestEventValue` hasn't changed, this is still this event, but the
        // status has changed to `LocalHasBeenSent`.
        {
            let expected_event_id = event_id!("$ev1");
            let update = RoomSendQueueUpdate::SentEvent {
                transaction_id: transaction_id_1,
                event_id: expected_event_id.to_owned(),
            };

            // The `LatestEventValue` hasn't changed.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalHasBeenSent {
                    value with body = "B",
                    event_id => {
                        assert_eq!(event_id, expected_event_id);
                    }
                }
            );

            assert!(buffer.buffer.is_empty());
        }
    }

    #[async_test]
    async fn test_local_replaced_local_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");

        // Receiving two `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in [(&transaction_id_0, "A"), (&transaction_id_1, "B")] {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 2);

            value.unwrap()
        };

        // Receiving a `ReplacedLocalEvent` targeting the first event. The
        // `LatestEventValue` must not change.
        let previous_value = {
            let transaction_id = &transaction_id_0;
            let LocalEchoContent::Event { serialized_event: new_content, .. } =
                new_local_echo_content(&room_send_queue, transaction_id, "A.")
            else {
                panic!("oopsy");
            };

            let update = RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: transaction_id.clone(),
                new_content,
            };

            // The `LatestEventValue` hasn't changed, it still matches the
            // latest local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 2);

            value
        };

        // Receiving a `ReplacedLocalEvent` targeting the second (so the last)
        // event. The `LatestEventValue` is changing.
        {
            let transaction_id = &transaction_id_1;
            let LocalEchoContent::Event { serialized_event: new_content, .. } =
                new_local_echo_content(&room_send_queue, transaction_id, "B.")
            else {
                panic!("oopsy");
            };

            let update = RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: transaction_id.clone(),
                new_content,
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but with its new content.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B."
            );

            assert_eq!(buffer.buffer.len(), 2);
        }
    }

    #[async_test]
    async fn test_local_replaced_local_event_by_a_non_suitable_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id = OwnedTransactionId::from("txnid0");

        // Receiving one `NewLocalEvent`.
        let previous_value = {
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // The `LatestEventValue` matches the new local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            assert_eq!(buffer.buffer.len(), 1);

            value
        };

        // Receiving a `ReplacedLocalEvent` targeting the first event. Sadly,
        // the new event cannot be mapped to a `LatestEventValue`! The first
        // event is removed from the buffer, and the `LatestEventValue` becomes
        // `None` because there is no other alternative.
        {
            let new_content = SerializableEventContent::new(&AnyMessageLikeEventContent::Reaction(
                ReactionEventContent::new(Annotation::new(
                    owned_event_id!("$ev0"),
                    "+1".to_owned(),
                )),
            ))
            .unwrap();

            let update = RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: transaction_id.clone(),
                new_content,
            };

            // The `LatestEventValue` has changed!
            assert_matches!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    previous_value,
                    user_id,
                    None
                )
                .await,
                None
            );

            assert_eq!(buffer.buffer.len(), 0);
        }
    }

    #[async_test]
    async fn test_local_replaced_local_event_twice() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id = OwnedTransactionId::from("txnid0");

        // Receiving one `NewLocalEvent`.
        let previous_value = {
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // The `LatestEventValue` matches the new local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            assert_eq!(buffer.buffer.len(), 1);

            value
        };

        // Receiving a `ReplacedLocalEvent` targeting the event. The
        // `LatestEventValue` is changing.
        {
            let LocalEchoContent::Event { serialized_event: new_content, .. } =
                new_local_echo_content(&room_send_queue, &transaction_id, "B")
            else {
                panic!("oopsy");
            };

            let update = RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: transaction_id.clone(),
                new_content,
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but with its new content.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value.clone(), user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 1);
        }

        // Receiving another `ReplacedLocalEvent` targeting the event. The
        // `LatestEventValue` is changing again.
        {
            let LocalEchoContent::Event { serialized_event: new_content, .. } =
                new_local_echo_content(&room_send_queue, &transaction_id, "C")
            else {
                panic!("oopsy");
            };

            let update = RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: transaction_id.clone(),
                new_content,
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but with its new content.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "C"
            );

            assert_eq!(buffer.buffer.len(), 1);
        }
    }

    #[async_test]
    async fn test_local_send_unrecoverable_error() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");

        // Receiving two `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in [(&transaction_id_0, "A"), (&transaction_id_1, "B")] {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 2);

            value.unwrap()
        };

        // Receiving a `SendError` targeting the first event. Only that one
        // “cannot be sent”. Not as in the upstream SDK, where the following ones
        // go along.
        let previous_value = {
            let update = RoomSendQueueUpdate::SendError {
                transaction_id: transaction_id_0.clone(),
                error: Arc::new(Error::UnknownError("oopsy".to_owned().into())),
                is_recoverable: false,
            };

            // The `LatestEventValue` still matches the latest local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 2);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalCannotBeSent(_));
            assert_matches!(&buffer.buffer[1].1, LatestEventValue::LocalIsSending(_));

            value
        };

        // Receiving a `SentEvent` targeting the first event. The
        // `LatestEventValue` must change: since an event has been sent, the
        // following events are now “is sending”.
        {
            let update = RoomSendQueueUpdate::SentEvent {
                transaction_id: transaction_id_0.clone(),
                event_id: owned_event_id!("$ev0"),
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but it's “is sending”.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 1);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalIsSending(_));
        }
    }

    #[async_test]
    async fn test_local_send_recoverable_error() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");

        // Receiving two `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in [(&transaction_id_0, "A"), (&transaction_id_1, "B")] {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 2);

            value.unwrap()
        };

        // Receiving a `SendError` targeting the first event. The
        // `LatestEventValue` doesn't change, because the sending error is
        // recoverable (and thus will be retried soon, or as soon as network
        // comes back).
        let previous_value = {
            let update = RoomSendQueueUpdate::SendError {
                transaction_id: transaction_id_0.clone(),
                error: Arc::new(Error::UnknownError("no more network".to_owned().into())),
                is_recoverable: true,
            };

            // The `LatestEventValue` still matches the latest local event and
            // should still be marked as a local being sent.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 2);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalIsSending(_));
            assert_matches!(&buffer.buffer[1].1, LatestEventValue::LocalIsSending(_));

            value
        };

        // Receiving a `SentEvent` targeting the first event. The
        // `LatestEventValue` must change: since an event has been sent, the
        // following events are now “is sending”.
        {
            let update = RoomSendQueueUpdate::SentEvent {
                transaction_id: transaction_id_0.clone(),
                event_id: owned_event_id!("$ev0"),
            };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but it's “is sending”.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 1);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalIsSending(_));
        }
    }

    #[async_test]
    async fn test_local_retry_event() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id_0 = OwnedTransactionId::from("txnid0");
        let transaction_id_1 = OwnedTransactionId::from("txnid1");

        // Receiving two `NewLocalEvent`s.
        let previous_value = {
            let mut value = None;

            for (transaction_id, body) in [(&transaction_id_0, "A"), (&transaction_id_1, "B")] {
                let content = new_local_echo_content(&room_send_queue, transaction_id, body);

                let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                    transaction_id: transaction_id.clone(),
                    content,
                });

                // The `LatestEventValue` matches the new local event.
                value = Some(assert_local_value_matches_room_message_with_body!(
                    Builder::new_local(&update, &mut buffer, &room_event_cache, value.unwrap_or_default(), user_id, None).await,
                    LatestEventValue::LocalIsSending => with body = body
                ));
            }

            assert_eq!(buffer.buffer.len(), 2);

            value.unwrap()
        };

        // Receiving a `SendError` targeting the first event. Only that one
        // “cannot be sent”. Not as in the upstream SDK, where the following ones
        // go along.
        let previous_value = {
            let update = RoomSendQueueUpdate::SendError {
                transaction_id: transaction_id_0.clone(),
                error: Arc::new(Error::UnknownError("oopsy".to_owned().into())),
                is_recoverable: false,
            };

            // The `LatestEventValue` still matches the latest local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 2);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalCannotBeSent(_));
            assert_matches!(&buffer.buffer[1].1, LatestEventValue::LocalIsSending(_));

            value
        };

        // Receiving a `RetryEvent` targeting the first event. The
        // `LatestEventValue` must change: this local event and its following
        // must be “is sending”.
        {
            let update =
                RoomSendQueueUpdate::RetryEvent { transaction_id: transaction_id_0.clone() };

            // The `LatestEventValue` has changed, it still matches the latest
            // local event but it's “is sending”.
            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, previous_value, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "B"
            );

            assert_eq!(buffer.buffer.len(), 2);
            assert_matches!(&buffer.buffer[0].1, LatestEventValue::LocalIsSending(_));
            assert_matches!(&buffer.buffer[1].1, LatestEventValue::LocalIsSending(_));
        }
    }

    #[async_test]
    async fn test_local_media_upload() {
        let (client, _room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id = OwnedTransactionId::from("txnid");

        // Receiving a `NewLocalEvent`.
        let previous_value = {
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "A");

            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // The `LatestEventValue` matches the new local event.
            let value = assert_local_value_matches_room_message_with_body!(
                Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await,
                LatestEventValue::LocalIsSending => with body = "A"
            );

            assert_eq!(buffer.buffer.len(), 1);

            value
        };

        // Receiving a `MediaUpload` targeting the first event. The
        // `LatestEventValue` must not change as `MediaUpload` are ignored.
        {
            let update = RoomSendQueueUpdate::MediaUpload {
                related_to: transaction_id,
                file: None,
                index: 0,
                progress: AbstractProgress { current: 0, total: 0 },
            };

            // The `LatestEventValue` has changed somehow, it tells no new
            // `LatestEventValue` is computed.
            assert_matches!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    previous_value,
                    user_id,
                    None
                )
                .await,
                None
            );

            assert_eq!(buffer.buffer.len(), 1);
        }
    }

    /// Not part of the upstream SDK: of two changes that wait to be sent, the
    /// later one is shown.
    #[async_test]
    async fn test_local_edits_of_what_was_sent() {
        let (client, room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();
        let sent = event_id!("$sent");
        let f = EventFactory::new().sender(user_id).room(&room_id);
        let shown = LatestEventValue::Remote(f.text_msg("a").event_id(sent).into());
        let time = shown.timestamp();
        let mut buffer = BufferOfValuesForLocalEvents::new();

        let edit = |transaction_id: &str, target: &EventId, body: &str| {
            let transaction_id = OwnedTransactionId::from(transaction_id);
            let content = RoomMessageEventContent::text_plain(body)
                .make_replacement(ReplacementMetadata::new(target.to_owned(), None));
            RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                content: LocalEchoContent::Event {
                    serialized_event: SerializableEventContent::new(
                        &AnyMessageLikeEventContent::RoomMessage(content),
                    )
                    .unwrap(),
                    send_handle: SendHandle::new(
                        room_send_queue.clone(),
                        transaction_id.clone(),
                        MilliSecondsSinceUnixEpoch::now(),
                    ),
                    send_error: None,
                },
                transaction_id,
            })
        };

        let mut value = shown;
        for (transaction_id, body) in [("t1", "b"), ("t2", "c")] {
            let update = edit(transaction_id, sent, body);
            value =
                Builder::new_local(&update, &mut buffer, &room_event_cache, value, user_id, None)
                    .await
                    .unwrap();
            assert_matches!(&value, LatestEventValue::LocalIsSending(local) => {
                let content = local.content.raw().0.get_field::<String>("body").unwrap();
                assert_eq!(content.unwrap(), body);
                let changes = local.content.raw().0.get_field::<ruma::OwnedEventId>(super::CHANGES);
                let changes = changes.unwrap();
                assert_eq!(changes.as_deref(), Some(sent));
            });
            assert_eq!(value.timestamp(), time);
        }

        // It isn't about another message.
        let update = edit("t3", event_id!("$other"), "d");
        let other =
            Builder::new_local(&update, &mut buffer, &room_event_cache, value, user_id, None).await;
        assert!(other.is_none());
    }

    /// Not part of the upstream SDK: a message that couldn't be sent isn't shown
    /// instead of what others wrote after it.
    #[async_test]
    async fn test_local_that_cannot_be_sent_is_older_than_a_remote() {
        let (client, room_id, room_send_queue, room_event_cache) = local_prelude().await;
        let user_id = client.user_id().unwrap();
        let f = EventFactory::new().sender(user_id).room(&room_id);
        let mut buffer = BufferOfValuesForLocalEvents::new();

        for (transaction_id, body) in [("t1", "failed"), ("t2", "cancelled")] {
            let transaction_id = OwnedTransactionId::from(transaction_id);
            let content = new_local_echo_content(&room_send_queue, &transaction_id, body);
            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho { transaction_id, content });
            let none = LatestEventValue::None;
            Builder::new_local(&update, &mut buffer, &room_event_cache, none, user_id, None).await;
        }
        buffer.mark_cannot_be_sent(&OwnedTransactionId::from("t1"));

        let later = MilliSecondsSinceUnixEpoch::now().get() + uint!(5_000);
        let news = f.text_msg("news").event_id(event_id!("$news"));
        let news = news.server_ts(MilliSecondsSinceUnixEpoch(later)).into_event();
        room_event_cache.insert_sent_event_from_send_queue(news).await.unwrap();

        let update = RoomSendQueueUpdate::CancelledLocalEvent {
            transaction_id: OwnedTransactionId::from("t2"),
        };
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_local(&update, &mut buffer, &room_event_cache, LatestEventValue::None, user_id, None).await
            => with body = "news"
        );
    }

    #[async_test]
    async fn test_local_fallbacks_to_remote_when_empty() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event_factory.text_msg("hello").event_id(event_id_0).into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();

        let mut buffer = BufferOfValuesForLocalEvents::new();

        // We get a `Remote` because there is no `Local*` values!
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_local(
                // An update that won't create a new `LatestEventValue`: it maps
                // to zero existing local value.
                &RoomSendQueueUpdate::SentEvent {
                    transaction_id: OwnedTransactionId::from("txnid"),
                    event_id: event_id_1.to_owned(),
                },
                &mut buffer,
                &room_event_cache,
                LatestEventValue::None,
                user_id,
                None,
            )
            .await
            => with body = "hello"
        );
    }

    #[async_test]
    async fn test_local_sent_event_resolves_to_remote_when_remote_echo_is_processed_first() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let sent_event_id = event_id!("$ev0");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            // The event that was sent and already synced back.
                            event_factory.text_msg("hello").event_id(sent_event_id).into(),
                        ],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();
        let send_queue = client.send_queue();
        let room = client.get_room(room_id).unwrap();
        let room_send_queue = send_queue.for_room(room);

        let mut buffer = BufferOfValuesForLocalEvents::new();
        let transaction_id = OwnedTransactionId::from("txnid0");

        // Step 1: A local event is being sent (added to the buffer).
        let previous_value = {
            let content = new_local_echo_content(&room_send_queue, &transaction_id, "hello");
            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            assert_local_value_matches_room_message_with_body!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    LatestEventValue::None,
                    user_id,
                    None,
                )
                .await,
                LatestEventValue::LocalIsSending => with body = "hello"
            )
        };
        assert_eq!(buffer.buffer.len(), 1);

        // Step 2: The SentEvent update arrives. The buffer is now empty but the
        // remote echo has already been processed and the event was added to the
        // cache. The builder should resolve to LatestEventValue::Remote.
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_local(
                &RoomSendQueueUpdate::SentEvent {
                    transaction_id,
                    event_id: sent_event_id.to_owned(),
                },
                &mut buffer,
                &room_event_cache,
                previous_value,
                user_id,
                None,
            )
            .await
            => with body = "hello"
        );
        assert!(buffer.buffer.is_empty());
    }

    #[async_test]
    async fn test_local_redaction() {
        let room_id = room_id!("!r0");
        let user_id = user_id!("@mnt_io:matrix.org");
        let event_factory = EventFactory::new().sender(user_id).room(room_id);
        let event_id = event_id!("$ev0");

        // Initialise the event cache store.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event_factory.text_msg("hello").event_id(event_id).into()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Create the room.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _) = event_cache.room(room_id).await.unwrap();
        let send_queue = client.send_queue();
        let room = client.get_room(room_id).unwrap();
        let room_send_queue = send_queue.for_room(room);

        let mut buffer = BufferOfValuesForLocalEvents::new();

        // We get a `Remote` because there is no `Local*` values!
        assert_remote_value_matches_room_message_with_body!(
            Builder::new_local(
                // An update that won't create a new `LatestEventValue`: it maps
                // to zero existing local value.
                &RoomSendQueueUpdate::SentEvent {
                    transaction_id: OwnedTransactionId::from("txnid"),
                    event_id: event_id.to_owned(),
                },
                &mut buffer,
                &room_event_cache,
                LatestEventValue::None,
                user_id,
                None,
            )
            .await
            => with body = "hello"
        );

        // A local redaction of the latest event value is being sent
        {
            let previous_value =
                LatestEventValue::Remote(remote_room_message(event_id!("$foo"), "Hello world"));

            let transaction_id = OwnedTransactionId::from("txnid0");
            let content = LocalEchoContent::Redaction {
                redacts: event_id.to_owned(),
                reason: Some("whatever".to_owned()),
                send_handle: SendHandle::new(
                    room_send_queue.clone(),
                    transaction_id.clone(),
                    MilliSecondsSinceUnixEpoch::now(),
                ),
                send_error: None,
            };
            let update = RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                transaction_id: transaction_id.clone(),
                content,
            });

            // Local redactions are currently ignored.
            assert_matches!(
                Builder::new_local(
                    &update,
                    &mut buffer,
                    &room_event_cache,
                    previous_value,
                    user_id,
                    None
                )
                .await,
                None
            );
        };
        assert_eq!(buffer.buffer.len(), 0);
    }
}
