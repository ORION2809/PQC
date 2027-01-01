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

use std::{
    collections::{BTreeMap, BTreeSet},
    iter::empty,
    mem,
    time::Duration,
};

use eyeball::SharedObservable;
use eyeball_im::VectorDiff;
use matrix_sdk_base::{
    RoomInfoNotableUpdateReasons, apply_redaction,
    event_cache::{
        Event, Gap,
        store::{DEFAULT_CHUNK_CAPACITY, EventCacheStoreLockGuard},
    },
    linked_chunk::{
        ChunkContent, ChunkIdentifier, LinkedChunkId, OwnedLinkedChunkId,
        Position, Update, lazy_loader,
    },
    read_receipts::ReadReceipts,
    serde_helpers::extract_redaction_target,
    sync::Timeline,
};
use matrix_sdk_common::executor::spawn;
use ruma::{
    EventId, OwnedEventId, OwnedRoomId, OwnedUserId,
    events::{
        receipt::ReceiptEventContent, relation::RelationType,
        room::redaction::SyncRoomRedactionEvent,
    },
    room_version_rules::RoomVersionRules,
    time::Instant,
};
use tracing::{debug, error, instrument, trace};

#[cfg(feature = "post-quantum")]
use super::super::super::known_events::{keep_known_events, keep_what_changed};
#[cfg(feature = "e2e-encryption")]
use super::super::super::redecryptor::MaybeResolvedEvent;
use super::{
    super::{
        super::{
            EventCacheError, EventsOrigin, RoomEventCacheGenericUpdate,
            back_pagination_queue::BackPaginationQueue,
            deduplicator::{DeduplicationOutcome, filter_duplicate_events},
            persistence::{
                find_event, find_event_relations, find_event_with_relations,
                go_back_to_what_is_stored, load_linked_chunk_metadata, repair_order,
                send_updates_to_store,
            },
            states::{ReloadPreprocessing, StateLockReadGuard, StateLockWriteGuard},
        },
        EventLocation, TimelineVectorDiffs,
        event_linked_chunk::EventLinkedChunk,
        pagination::SharedPaginationStatus,
        read_receipts::{
            MaybeReceiptEventContent, READ_RECEIPT_MAX_BATCHES, RoomReadReceiptEventFilter,
            UnreadBefore,
            compute_unread_counts,
        },
        subscriber::SubscribersHandle,
    },
    RFindMapOutcome, RoomEventCacheUpdate, RoomEventCacheUpdateSender, sort_positions_descending,
};
#[cfg(feature = "e2e-encryption")]
use crate::event_cache::redecryptor;
use crate::{event_cache::caches::room::LinkedChunkUpdateSender, room::WeakRoom};

pub struct RoomEventCacheState {
    /// Whether thread support has been enabled for the event cache.
    pub enabled_thread_support: bool,

    /// The room this state relates to.
    pub room_id: OwnedRoomId,

    /// A weak reference to the actual room.
    pub(in super::super::super) weak_room: WeakRoom,

    /// The user's own user id.
    pub own_user_id: OwnedUserId,

    /// The loaded events for the current room, that is, the in-memory linked
    /// chunk for this room.
    room_linked_chunk: EventLinkedChunk,

    pagination_status: SharedObservable<SharedPaginationStatus>,

    /// A clone of [`super::RoomEventCacheInner::update_sender`].
    ///
    /// This is used only by the [`RoomEventCacheStateLock::read`] and
    /// [`RoomEventCacheStateLock::write`] when the state must be reset.
    pub update_sender: RoomEventCacheUpdateSender,

    /// A clone of
    /// [`super::super::EventCacheInner::linked_chunk_update_sender`].
    pub(super) linked_chunk_update_sender: LinkedChunkUpdateSender,

    /// The rules for the version of this room.
    room_version_rules: RoomVersionRules,

    /// Have we ever waited for a previous-batch-token to come from sync, in the
    /// context of pagination? We do this at most once per room, the first time
    /// we try to run backward pagination. We reset that upon clearing the
    /// timeline events.
    waited_for_initial_prev_token: bool,

    /// Our sent events that sync hasn't returned yet, and that the last sync
    /// missed.
    send_queue_events_missed_by_sync: Vec<OwnedEventId>,

    /// Not part of the upstream SDK: what comes next as if sync had told it is an
    /// event that was here already.
    pub(super) only_looks_again: bool,

    /// Not part of the upstream SDK: the newest event of an answer that this
    /// room began with, because it was opened before sync told anything of it.
    /// A sync that was on its way at that moment knows less than that answer.
    pub(super) began_with_an_answer_up_to: Option<(OwnedEventId, Instant)>,

    /// A handle for subscribers.
    subscribers_handle: SubscribersHandle,

    /// A handle to the shared back-pagination queue.
    back_pagination_queue: Option<BackPaginationQueue>,

    /// Not part of the upstream SDK: the unread events that aren't in memory.
    unread_before: Option<UnreadBefore>,

    /// Not part of the upstream SDK: when more was asked for to count what is
    /// unread before a gap.
    asked_for_unread: Option<Instant>,
}

/// Not part of the upstream SDK: how long a room counts as one that
/// has just begun. See `began_with_an_answer_up_to`.
pub(super) const BEGINS: Duration = Duration::from_secs(60);

/// Not part of the upstream SDK: what the homeserver told about a room, and in
/// which order. If an event is missing later, or stands in the wrong place, this
/// says how that came. Only the test users switch it on.
pub(super) fn note_news(room_id: &ruma::RoomId, from: &str, limited: bool, events: &[Event]) {
    tracing::debug!(
        target: "matrix_sdk::news",
        %room_id,
        limited,
        "{from}: {:?}",
        events
            .iter()
            .filter_map(|event| Some(event.event_id()?.as_str().get(..7)?.to_owned()))
            .collect::<Vec<_>>()
    );
}

/// The same, for how the events in memory stand after that.
pub(super) fn note_shape(room_id: &ruma::RoomId, linked_chunk: &EventLinkedChunk) {
    if !tracing::enabled!(target: "matrix_sdk::news", tracing::Level::DEBUG) {
        return;
    }
    let short = |event: Option<&Event>| {
        event.and_then(|event| Some(event.event_id()?.as_str().get(..7)?.to_owned()))
    };
    let chunks = linked_chunk.chunks().map(|chunk| {
        let number = chunk.identifier().index();
        match chunk.content() {
            ChunkContent::Gap(_) => format!("{number} gap"),
            ChunkContent::Items(events) => format!(
                "{number} {}x{:?}-{:?}",
                events.len(),
                short(events.first()),
                short(events.last())
            ),
        }
    });
    let chunks = chunks.collect::<Vec<_>>().join(", ").replace(['"'], "").replace("Some", "");
    tracing::debug!(target: "matrix_sdk::news", %room_id, "now: {chunks}");
}

impl RoomEventCacheState {
    /// Create a new state, or reload it from storage if it's been enabled.
    ///
    /// Not all events are going to be loaded. Only a portion of them. The
    /// [`EventLinkedChunk`] relies on a [`LinkedChunk`] to store all events.
    /// Only the last chunk will be loaded. It means the events are loaded from
    /// the most recent to the oldest. To load more events, see
    /// [`RoomPagination`].
    ///
    /// [`LinkedChunk`]: matrix_sdk_common::linked_chunk::LinkedChunk
    /// [`RoomPagination`]: super::RoomPagination
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        own_user_id: OwnedUserId,
        room_id: OwnedRoomId,
        weak_room: WeakRoom,
        room_version_rules: RoomVersionRules,
        enabled_thread_support: bool,
        update_sender: RoomEventCacheUpdateSender,
        linked_chunk_update_sender: LinkedChunkUpdateSender,
        store_guard: EventCacheStoreLockGuard,
        pagination_status: SharedObservable<SharedPaginationStatus>,
        back_pagination_queue: Option<BackPaginationQueue>,
    ) -> Result<Self, EventCacheError> {
        let linked_chunk_id = LinkedChunkId::Room(&room_id);

        // Load the full linked chunk's metadata, so as to feed the order
        // tracker, and the last chunk.
        //
        // Upstream clears the event cache if that fails. See `repair_order`.
        let load = async || {
            let metadata = load_linked_chunk_metadata(&store_guard, linked_chunk_id).await?;
            let (last_chunk, chunk_identifier_generator) =
                store_guard.load_last_chunk(linked_chunk_id).await?;
            let linked_chunk =
                lazy_loader::from_last_chunk(last_chunk, chunk_identifier_generator)?;
            Ok::<_, EventCacheError>((metadata, linked_chunk))
        };
        let (full_linked_chunk_metadata, linked_chunk) = match load().await {
            Ok(loaded) => loaded,
            Err(err) => {
                error!("error when loading a linked chunk from the store: {err}");
                repair_order(&store_guard, linked_chunk_id, err).await?;
                load().await?
            }
        };

        Ok(RoomEventCacheState {
            own_user_id,
            enabled_thread_support,
            room_id,
            weak_room,
            room_linked_chunk: EventLinkedChunk::with_initial_linked_chunk(
                linked_chunk,
                full_linked_chunk_metadata,
            ),
            pagination_status,
            update_sender,
            linked_chunk_update_sender,
            room_version_rules,
            waited_for_initial_prev_token: false,
            send_queue_events_missed_by_sync: Vec::new(),
            only_looks_again: false,
            began_with_an_answer_up_to: None,
            subscribers_handle: Default::default(),
            back_pagination_queue,
            unread_before: None,
            asked_for_unread: None,
        })
    }

    /// The counts of all unread events, if all of them are in memory or were
    /// counted before. Not part of the upstream SDK.
    ///
    /// More can have been loaded since they were counted last, so they are
    /// counted once more. Nothing is saved: the next event does that.
    async fn all_unread(&self) -> Option<ReadReceipts> {
        let room = self.weak_room.get()?;
        let client = room.client();
        let event_filter = RoomReadReceiptEventFilter::new(self, &client);
        let mut read_receipts = room.read_receipts().clone();

        compute_unread_counts(
            &self.own_user_id,
            None,
            &self.room_linked_chunk,
            &event_filter,
            &mut read_receipts,
            None,
        )
        .await;

        (UnreadBefore::is_needless(&self.room_linked_chunk, &read_receipts)
            || self.unread_before.as_ref().is_some_and(|before| {
                before.add_to(
                    &self.own_user_id,
                    &self.room_linked_chunk,
                    &event_filter,
                    &mut read_receipts,
                )
            })
            // The last one that was read is so far back that it isn't looked for
            // any further. As many as these are unread at least. To forget that
            // would mean to load all of them once more with every new event.
            || self.room_linked_chunk.chunks().count() >= READ_RECEIPT_MAX_BATCHES)
        .then_some(read_receipts)
    }

    /// Those of them that aren't in memory. Not part of the upstream SDK.
    fn unread_out_of_memory(&self, unread: &ReadReceipts) -> Option<UnreadBefore> {
        let client = self.weak_room.get()?.client();
        let event_filter = RoomReadReceiptEventFilter::new(self, &client);

        UnreadBefore::new(&self.own_user_id, &self.room_linked_chunk, &event_filter, unread)
    }

    /// Return a read-only reference to the underlying room linked chunk.
    pub fn room_linked_chunk(&self) -> &EventLinkedChunk {
        &self.room_linked_chunk
    }
}

impl<'a> StateLockReadGuard<'a, RoomEventCacheState> {
    /// Return a reference to subscribers handle.
    pub fn subscribers_handle(&self) -> &SubscribersHandle {
        &self.state.subscribers_handle
    }

    /// See documentation of [`find_event`].
    pub async fn find_event(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(EventLocation, Event)>, EventCacheError> {
        find_event(event_id, &self.room_id, &self.room_linked_chunk, &self.store).await
    }

    /// See documentation of [`find_event_with_relations`].
    pub async fn find_event_with_relations(
        &self,
        event_id: &EventId,
        filters: Option<Vec<RelationType>>,
    ) -> Result<Option<(Event, Vec<Event>)>, EventCacheError> {
        find_event_with_relations(
            event_id,
            &self.room_id,
            filters,
            &self.room_linked_chunk,
            &self.store,
        )
        .await
    }

    /// See documentation of [`find_event_with_latest_edits`].
    #[cfg(feature = "experimental-search")]
    pub async fn find_event_with_latest_edits(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(Event, Vec<Event>)>, EventCacheError> {
        crate::event_cache::persistence::find_event_with_latest_edits(
            event_id,
            &self.room_id,
            &self.room_linked_chunk,
            &self.store,
        )
        .await
    }

    /// See documentation of [`find_event_relations`].
    pub async fn find_event_relations(
        &self,
        event_id: &EventId,
        filters: Option<Vec<RelationType>>,
    ) -> Result<Vec<Event>, EventCacheError> {
        find_event_relations(event_id, &self.room_id, filters, &self.room_linked_chunk, &self.store)
            .await
    }

    //// Find a single event in this room, starting from the most recent event.
    /// The `predicate` receives the current event as its single argument.
    ///
    /// **Warning**! It looks into the loaded events from the in-memory linked
    /// chunk **only**. It doesn't look inside the storage, contrary to
    /// [`Self::find_event`].
    pub fn rfind_map_event_in_memory_by<O, P>(&self, mut predicate: P) -> Option<O>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        self.state.room_linked_chunk.revents().find_map(|(_, event)| predicate(event))
    }

    /// Find a single event in this room, starting from the most recent event,
    /// and carrying on through the stored chunks preceding the in-memory ones,
    /// until a gap or the start of the room.
    ///
    /// The `predicate` receives the current event as its single argument.
    ///
    /// The `max_stored_chunks` dictates up to how many paginations we can do in
    /// the store if no suitable latest event is found in memory.
    pub async fn rfind_map_event_until_gap_by<O, P>(
        &self,
        max_stored_chunks: usize,
        mut predicate: P,
    ) -> Result<RFindMapOutcome<O>, EventCacheError>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        if let Some(found) = self.rfind_map_event_in_memory_by(&mut predicate) {
            return Ok(RFindMapOutcome::Found(found));
        }

        if max_stored_chunks == 0 {
            return Ok(RFindMapOutcome::ReachedLimit);
        }

        // Events behind an in-memory gap are unknown, so they may be newer than
        // anything stored before it.
        if self.state.room_linked_chunk.rgap().is_some() {
            return Ok(RFindMapOutcome::ReachedGap);
        }

        let linked_chunk_id = LinkedChunkId::Room(&self.state.room_id);
        let first_chunk_id = self.state.room_linked_chunk.first_chunk().identifier();
        let mut prev_chunk_id = first_chunk_id;

        for _ in 0..max_stored_chunks {
            let Some(chunk) =
                self.store.load_previous_chunk(linked_chunk_id, prev_chunk_id).await?
            else {
                return Ok(RFindMapOutcome::ReachedStart);
            };
            match chunk.content {
                ChunkContent::Gap(_) => return Ok(RFindMapOutcome::ReachedGap),
                ChunkContent::Items(events) => {
                    if let Some(found) = events.iter().rev().find_map(&mut predicate) {
                        return Ok(RFindMapOutcome::Found(found));
                    }
                }
            }

            prev_chunk_id = chunk.identifier;
        }

        Ok(RFindMapOutcome::ReachedLimit)
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        EventCacheStoreLockGuard::is_dirty(&self.store)
    }
}

impl<'a> StateLockWriteGuard<'a, RoomEventCacheState> {
    /// Return a mutable reference to the underlying room linked chunk.
    pub fn room_linked_chunk_mut(&mut self) -> &mut EventLinkedChunk {
        &mut self.state.room_linked_chunk
    }

    /// Get the `waited_for_initial_prev_token` value.
    pub fn waited_for_initial_prev_token(&self) -> bool {
        self.state.waited_for_initial_prev_token
    }

    /// Get a mutable reference to the `waited_for_initial_prev_token` value.
    pub fn waited_for_initial_prev_token_mut(&mut self) -> &mut bool {
        &mut self.state.waited_for_initial_prev_token
    }

    /// See documentation of [`find_event`].
    pub async fn find_event(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(EventLocation, Event)>, EventCacheError> {
        find_event(event_id, &self.room_id, &self.room_linked_chunk, &self.store).await
    }

    /// Not part of the upstream SDK: start again from what the store holds, and
    /// say so.
    pub async fn reload_from_store(&mut self) -> Result<(), EventCacheError> {
        let diffs = self.reload(ReloadPreprocessing::None).await?;
        let room_id = self.state.room_id.clone();
        self.state.update_sender.send(
            RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                diffs,
                origin: EventsOrigin::Cache,
            }),
            Some(RoomEventCacheGenericUpdate { room_id }),
        );
        Ok(())
    }

    /// Reload the room: only the last events will be reloaded, shrinking the
    /// in-memory size of the cache.
    ///
    /// If `preprocessing` is set to [`ReloadPreprocessing::ForgetAll`], all
    /// events will be erased before reloaded.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn reload(
        &mut self,
        preprocessing: ReloadPreprocessing,
    ) -> Result<Vec<VectorDiff<Event>>, EventCacheError> {
        match preprocessing {
            ReloadPreprocessing::ForgetAll => {
                // Clear the `LinkedChunk` and broadcast the updates to the
                // store.
                self.room_linked_chunk_mut().reset();
                self.propagate_changes().await?;
                self.state.began_with_an_answer_up_to = None;

                // Reset the pagination state too: pretend we never waited for
                // the initial prev-batch token, and indicate that we're not at
                // the start of the timeline, since we don't know about that
                // anymore.
                *self.waited_for_initial_prev_token_mut() = false;

                // Note: this may cancel an ongoing pagination.
                self.state
                    .pagination_status
                    .set(SharedPaginationStatus::Idle { hit_timeline_start: false });
            }

            ReloadPreprocessing::None => {}
        }

        self.shrink_to_last_reloaded_chunk().await?;

        Ok(self.room_linked_chunk_mut().updates_as_vector_diffs())
    }

    /// If storage is enabled, unload all the chunks, then reloads only the last
    /// one.
    ///
    /// If storage's enabled, return a diff update that starts with a clear of
    /// all events; as a result, the caller may override any pending diff
    /// updates with the result of this function.
    ///
    /// Otherwise, returns `None`.
    #[instrument(skip(self))]
    async fn shrink_to_last_reloaded_chunk(&mut self) -> Result<(), EventCacheError> {
        self.state.unread_before = None;

        // Attempt to load the last chunk.
        let room_id = self.state.room_id.clone();
        let linked_chunk_id = LinkedChunkId::Room(&room_id);

        let store = &self.store;
        let load = async || {
            let metadata = load_linked_chunk_metadata(store, linked_chunk_id).await?;
            let (last_chunk, chunk_identifier_generator) =
                store.load_last_chunk(linked_chunk_id).await?;
            Ok::<_, EventCacheError>((metadata, last_chunk, chunk_identifier_generator))
        };
        let (full_linked_chunk_metadata, last_chunk, chunk_identifier_generator) =
            match load().await {
                Ok(loaded) => loaded,
                Err(err) => {
                    error!("error when reloading a linked chunk from the store: {err}");
                    repair_order(store, linked_chunk_id, err).await?;
                    load().await?
                }
            };

        debug!("unloading the linked chunk, and resetting it to its last chunk");

        // Remove all the chunks from the linked chunks, except for the last
        // one, and updates the chunk identifier generator.
        if let Err(err) = self.state.room_linked_chunk.shrink_to_last_reloaded_chunk(
            last_chunk,
            chunk_identifier_generator,
            full_linked_chunk_metadata,
        ) {
            error!("error when replacing the linked chunk: {err}");

            // Emptying it would take the order of all of them from the store.
            repair_order(store, linked_chunk_id, EventCacheError::LinkedChunkLoader(err)).await?;
            let (full_linked_chunk_metadata, last_chunk, chunk_identifier_generator) =
                load().await?;
            self.state.room_linked_chunk.shrink_to_last_reloaded_chunk(
                last_chunk,
                chunk_identifier_generator,
                full_linked_chunk_metadata,
            )?;

            // Reset the pagination state too: pretend we never waited for the
            // initial prev-batch token, and indicate that we're not at the
            // start of the timeline, since we don't know about that anymore.
            self.state.waited_for_initial_prev_token = false;

            // Note: this may cancel an ongoing pagination.
            self.state
                .pagination_status
                .set(SharedPaginationStatus::Idle { hit_timeline_start: false });

            return Ok(());
        }

        // Let pagination observers know that we may have not reached the start
        // of the timeline. This may cancel an ongoing pagination.
        self.state
            .pagination_status
            .set(SharedPaginationStatus::Idle { hit_timeline_start: false });

        Ok(())
    }

    /// Automatically shrink the room if there are no more subscribers, as
    /// indicated by the atomic number of active subscribers.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn auto_shrink_if_no_subscribers(
        &mut self,
    ) -> Result<Option<Vec<VectorDiff<Event>>>, EventCacheError> {
        let number_of_subscribers = self.state.subscribers_handle.count();

        trace!(number_of_subscribers, "received request to auto-shrink");

        if number_of_subscribers == 0 {
            // There is no more subscribers listening to this cache, we can
            // shrink the state to its last chunk to save memory.
            //
            // In theory, between the condition (`… == 0`) and this instruction,
            // a new subscriber could be created, creating a race, except that
            // this method takes a `&mut`, ensuring an exclusive access to the
            // state, ensuring no other subscribers can be created.
            let unread = self.state.all_unread().await;
            let gap = self.state.unread_before.as_ref().is_some_and(UnreadBefore::has_gap);
            self.shrink_to_last_reloaded_chunk().await?;
            let before = unread.and_then(|unread| self.state.unread_out_of_memory(&unread));
            self.state.unread_before =
                if gap { before.map(UnreadBefore::with_gap) } else { before };

            Ok(Some(self.state.room_linked_chunk.updates_as_vector_diffs()))
        } else {
            Ok(None)
        }
    }

    /// Shrink a room that nobody has open once many events came in.
    ///
    /// Not part of the upstream SDK. Rooms are shrunk there when their last
    /// subscriber goes. One that was never opened, or not since, kept every new
    /// event in memory until the app was closed, and its members decide how
    /// many there are and how long they are.
    pub(super) async fn shrink_if_long_without_subscribers(
        &mut self,
    ) -> Result<(), EventCacheError> {
        /// Up to the end of a chunk there can be this many anyway.
        const MOST: usize = 2 * DEFAULT_CHUNK_CAPACITY;

        if self.state.subscribers_handle.count() == 0
            && self.state.room_linked_chunk.events().count() > MOST
        {
            // Nobody is there to tell about the diffs.
            let _ = self.auto_shrink_if_no_subscribers().await?;
        }

        Ok(())
    }

    /// Remove events by their position, in `EventLinkedChunk` and in
    /// `EventCacheStore`.
    ///
    /// This method is purposely isolated because it must ensure that positions
    /// are sorted appropriately or it can be disastrous.
    #[instrument(skip_all)]
    pub async fn remove_events(
        &mut self,
        in_memory_events: Vec<(OwnedEventId, Position)>,
        in_store_events: Vec<(OwnedEventId, Position)>,
    ) -> Result<(), EventCacheError> {
        // In-store events.
        if !in_store_events.is_empty() {
            let mut positions = in_store_events
                .into_iter()
                .map(|(_event_id, position)| position)
                .collect::<Vec<_>>();

            sort_positions_descending(&mut positions);

            let updates =
                positions.into_iter().map(|pos| Update::RemoveItem { at: pos }).collect::<Vec<_>>();

            self.apply_store_only_updates(updates).await?;
        }

        // In-memory events.
        if in_memory_events.is_empty() {
            // Nothing else to do, return early.
            return Ok(());
        }

        // `remove_events_by_position` is responsible of sorting positions.
        self.state
            .room_linked_chunk
            .remove_events_by_position(
                in_memory_events.into_iter().map(|(_event_id, position)| position).collect(),
            )
            .expect("failed to remove an event");

        self.propagate_changes().await
    }

    /// Add to an answer of the server, oldest first, what it left out: events
    /// that stand here among those that it has. They're removed from their old
    /// places with the others.
    ///
    /// Not part of the upstream SDK. A homeserver leaves out what people wrote
    /// whom the user has blocked. Known from before that, it would stay where it
    /// is while all around it moves into the place of a gap, and stand far from
    /// where it belongs.
    ///
    /// `gap` is the one that the answer goes into. What stands behind it doesn't
    /// move.
    pub(super) async fn add_what_was_left_out(
        &self,
        events: &mut Vec<Event>,
        in_memory_events: &mut Vec<(OwnedEventId, Position)>,
        in_store_events: &mut Vec<(OwnedEventId, Position)>,
        gap: Option<ChunkIdentifier>,
    ) -> Result<(), EventCacheError> {
        // Only between two that it told again can something be missing.
        if in_memory_events.is_empty() && in_store_events.is_empty() {
            return Ok(());
        }

        let place_of = |all: &[(OwnedEventId, Position)], event: &Event| {
            all.iter().find(|(id, _)| event.event_id() == Some(id)).map(|(_, place)| *place)
        };

        // The homeserver leaves out all that somebody said, or nothing. It keeps what
        // they changed in the room.
        let heard = events
            .iter()
            .filter(|event| {
                !matches!(event.raw().get_field::<serde::de::IgnoredAny>("state_key"), Ok(Some(_)))
            })
            .filter_map(|event| event.sender())
            .collect::<BTreeSet<_>>();

        // What is known, oldest first, and whether it's in memory.
        let mut known = Vec::new();
        let linked_chunk = &self.state.room_linked_chunk;
        let mut oldest = linked_chunk.first_chunk().identifier();
        let mut in_store =
            in_store_events.iter().map(|(_, place)| place.chunk_identifier()).collect::<BTreeSet<_>>();
        while !in_store.is_empty()
            && let Some(chunk) = self
                .store
                .load_previous_chunk(LinkedChunkId::Room(&self.state.room_id), oldest)
                .await?
        {
            oldest = chunk.identifier;
            in_store.remove(&oldest);
            if let ChunkContent::Items(events) = chunk.content {
                for (index, event) in events.into_iter().enumerate().rev() {
                    known.push((Position::new(oldest, index), event, false));
                }
            }
        }
        known.reverse();
        for chunk in linked_chunk.chunks().take_while(|chunk| Some(chunk.identifier()) != gap) {
            if let ChunkContent::Items(events) = chunk.content() {
                for (index, event) in events.iter().enumerate() {
                    known.push((Position::new(chunk.identifier(), index), event.clone(), true));
                }
            }
        }

        // The last one before it that the answer has too, or that was added.
        let mut before: Option<Event> = None;
        // Our own copy of what we sent has the time at which its answer was here, and
        // somebody can have written in between. Only the server's copy has the right one.
        
        let heard_at = |event: &Event, events: &[Event]| {
            let it = events.iter().find(|one| one.event_id() == event.event_id());
            it.filter(|one| !one.waiting_on_remote_echo).and_then(|one| one.timestamp())
        };
        let mut last_heard = None;
        for (index, (place, event, in_memory)) in known.iter().cloned().enumerate() {
            let Some(event_id) = event.event_id().map(ToOwned::to_owned) else { continue };
            let told = if in_memory { &*in_memory_events } else { &*in_store_events };
            if place_of(told, &event) == Some(place) {
                last_heard = heard_at(&event, events).or(last_heard);
                before = Some(event);
                continue;
            }
            // Nobody blocks themselves. Ours stand in the wrong place now and then,
            // and the answer puts them right.
            if event
                .sender()
                .is_none_or(|sender| sender == self.state.own_user_id || heard.contains(&sender))
                || events.iter().any(|one| one.event_id() == event.event_id())
            {
                continue;
            }
            let Some(last) = &before else { continue };
            // Otherwise it's from before all that the answer tells.
            if event.timestamp() < last_heard {
                continue;
            }
            let Some(after) =
                events.iter().position(|one| one.event_id() == last.event_id()).map(|at| at + 1)
            else {
                continue;
            };
            let newer = events[after..]
                .iter()
                .position(|one| !one.waiting_on_remote_echo && one.timestamp() > event.timestamp());
            // Behind it can be ours alone. It doesn't pass the next one that stands
            // behind it here.
            let next = known[index + 1..].iter().find_map(|(place, one, in_memory)| {
                let told = if *in_memory { &*in_memory_events } else { &*in_store_events };
                (place_of(told, one) == Some(*place))
                    .then(|| events.iter().position(|other| other.event_id() == one.event_id()))
                    .flatten()
                    .filter(|at| *at >= after)
            });
            let end = next.unwrap_or(events.len());
            events.insert(newer.map_or(end, |at| (after + at).min(end)), event.clone());
            let told = if in_memory { &mut *in_memory_events } else { &mut *in_store_events };
            told.push((event_id, place));
            last_heard = event.timestamp();
            before = Some(event);
        }

        Ok(())
    }

    /// Insert the new ones of these events, oldest first, next to those that
    /// stand behind the gap already. Returns the ones that were inserted.
    ///
    /// Not part of the upstream SDK. To be called for a gap that isn't one,
    /// see [`AroundGap::RightAfterOlderOnes`].
    ///
    /// [`AroundGap::RightAfterOlderOnes`]: super::super::event_linked_chunk::AroundGap::RightAfterOlderOnes
    pub(super) async fn insert_next_to_known_events(
        &mut self,
        gap: ChunkIdentifier,
        events: Vec<Event>,
        mut in_memory_events: Vec<(OwnedEventId, Position)>,
        mut in_store_events: Vec<(OwnedEventId, Position)>,
    ) -> Result<Vec<Event>, EventCacheError> {
        let linked_chunk = &self.state.room_linked_chunk;
        let chunks_behind = linked_chunk
            .chunks()
            .map(|chunk| chunk.identifier())
            .skip_while(|identifier| *identifier != gap)
            .skip(1)
            .collect::<Vec<_>>();

        let mut settled = events
            .iter()
            .filter_map(|event| {
                let (_, position) = in_memory_events
                    .iter()
                    .find(|(event_id, _)| event.event_id() == Some(event_id))?;
                chunks_behind
                    .contains(&position.chunk_identifier())
                    .then(|| Some((event, linked_chunk.event_order(*position)?)))?
            })
            .collect::<Vec<_>>();

        // One of ours can stand in the wrong place, see
        // `EventLinkedChunk::stand_in_this_order`. Only one event stays then,
        // and all others are put around it.
        if !settled.is_sorted_by_key(|(_, order)| *order) {
            let own_user_id = Some(&self.state.own_user_id);
            let index = settled
                .iter()
                .position(|(event, _)| event.sender().as_ref() != own_user_id)
                .unwrap_or_default();
            settled = vec![settled[index]];
        }

        let settled = settled
            .into_iter()
            .filter_map(|(event, _)| Some(event.event_id()?.to_owned()))
            .collect::<BTreeSet<_>>();

        in_memory_events.retain(|(event_id, _)| !settled.contains(event_id));
        in_store_events.retain(|(event_id, _)| !settled.contains(event_id));
        self.remove_events(in_memory_events, in_store_events).await?;

        // Each new event goes behind the known one before it, or before the
        // first known one.
        let positions = self
            .state
            .room_linked_chunk
            .events()
            .filter_map(|(position, event)| {
                let event_id = settled.get(event.event_id()?)?;
                Some((event_id.clone(), position))
            })
            .collect::<BTreeMap<_, _>>();
        let is_settled =
            |event: &Event| event.event_id().and_then(|event_id| positions.get(event_id)).copied();

        let Some(mut place) = events.iter().find_map(is_settled) else { return Ok(Vec::new()) };
        let mut insertions = vec![(place, Vec::new())];

        for event in &events {
            if let Some(position) = is_settled(event) {
                place = Position::new(position.chunk_identifier(), position.index() + 1);
                insertions.push((place, Vec::new()));
            } else if let Some((_, group)) = insertions.last_mut() {
                group.push(event.clone());
            }
        }

        // Insert from the back, so that the positions before stay valid.
        for (position, group) in insertions.iter().rev().filter(|(_, group)| !group.is_empty()) {
            self.state
                .room_linked_chunk
                .insert_events_at(*position, group.clone())
                .expect("a known event must exist at its position");
        }

        Ok(insertions.into_iter().flat_map(|(_, group)| group).collect())
    }

    /// Drop the gaps that stand before this one with no events in between.
    ///
    /// Not part of the upstream SDK. In a busy room each sync brings a gap and
    /// the newest events. When a gap is filled, one answer of the server holds
    /// the events of many syncs, and their gaps stay behind, one after the
    /// other. What was missing there came with that answer, or comes with what
    /// this gap leads to. Each of them would cost a request that brings
    /// nothing.
    ///
    /// The chunk right before the first one in memory stays, even if it's
    /// empty, because the one in memory knows it.
    pub(super) async fn drop_needless_gaps_before(
        &mut self,
        gap: ChunkIdentifier,
    ) -> Result<(), EventCacheError> {
        if self.state.room_linked_chunk.first_chunk().identifier() != gap {
            return Ok(());
        }

        let linked_chunk_id = LinkedChunkId::Room(&self.state.room_id);
        let mut needless = Vec::new();
        let mut waiting = Vec::new();
        let mut current = gap;
        let mut is_next_to_memory = true;

        while let Some(chunk) = self.store.load_previous_chunk(linked_chunk_id, current).await? {
            current = chunk.identifier;

            match chunk.content {
                ChunkContent::Items(events) if !events.is_empty() => break,
                _ if is_next_to_memory => is_next_to_memory = false,
                ChunkContent::Items(_) => waiting.push(current),
                ChunkContent::Gap(_) => {
                    // Empty chunks go only together with a gap before them. The
                    // very first chunk can be an empty one, and stays.
                    needless.append(&mut waiting);
                    needless.push(current);
                }
            }
        }

        if needless.is_empty() {
            return Ok(());
        }

        self.apply_store_only_updates(needless.into_iter().map(Update::RemoveChunk).collect()).await
    }

    pub(super) async fn propagate_changes(&mut self) -> Result<(), EventCacheError> {
        let updates = self.state.room_linked_chunk.store_updates().take();

        self.send_updates_to_store(updates).await
    }

    /// Apply some updates that are effective only on the store itself.
    ///
    /// This method should be used only for updates that happen _outside_ the
    /// in-memory linked chunk. Such updates must be applied onto the ordering
    /// tracker as well as to the persistent storage.
    async fn apply_store_only_updates(
        &mut self,
        updates: Vec<Update<Event, Gap>>,
    ) -> Result<(), EventCacheError> {
        self.state.room_linked_chunk.order_tracker.map_updates(&updates);
        self.send_updates_to_store(updates).await
    }

    async fn send_updates_to_store(
        &mut self,
        updates: Vec<Update<Event, Gap>>,
    ) -> Result<(), EventCacheError> {
        let linked_chunk_id = OwnedLinkedChunkId::Room(self.state.room_id.clone());

        let result = send_updates_to_store(
            &self.store,
            linked_chunk_id.clone(),
            &self.state.linked_chunk_update_sender,
            updates,
        )
        .await;

        if result.is_err() {
            go_back_to_what_is_stored(
                &self.store,
                linked_chunk_id.as_ref(),
                &mut self.state.room_linked_chunk,
            )
            .await;
            self.state.send_queue_events_missed_by_sync.clear();
            // As after every reload.
            self.state
                .pagination_status
                .set(SharedPaginationStatus::Idle { hit_timeline_start: false });
        }

        result
    }

    /// Handle the result of a sync.
    ///
    /// It may send room event cache updates to the given sender, if it
    /// generated any of those.
    ///
    /// Returns `true` for the first part of the tuple if a new gap
    /// (previous-batch token) has been inserted, `false` otherwise.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn handle_sync(
        &mut self,
        mut timeline: Timeline,
        read_receipt_event: &MaybeReceiptEventContent,
    ) -> Result<(bool, Vec<VectorDiff<Event>>), EventCacheError> {
        #[cfg(feature = "post-quantum")]
        keep_what_changed(&self.state.room_id, &self.store, &mut timeline.events).await?;
        note_news(&self.state.room_id, "sync", timeline.limited, &timeline.events);

        // Not part of the upstream SDK: what sync tells first and what the server
        // answered before don't have to meet, and nothing says which of them is older.
        // Sync goes on from what it tells now, so the room begins with that, and the
        // rest is asked for again. Without a token there would be no way back to it.
        //
        // Later on somebody can have read and answered what is there, and the server
        // could take it all away like this. Then it stays, with a gap behind it.
        if timeline.prev_batch.is_some()
            && !timeline.events.iter().all(|event| event.waiting_on_remote_echo)
            && let Some((newest, since)) = self.state.began_with_an_answer_up_to.take()
            && !timeline.events.iter().any(|event| event.event_id() == Some(&newest))
        {
            if since.elapsed() < BEGINS {
                self.state.room_linked_chunk.reset();
                self.propagate_changes().await?;
            } else {
                timeline.limited = true;
            }
        }

        let mut prev_batch_token = timeline.prev_batch.take();

        let DeduplicationOutcome {
            all_events: mut events,
            mut in_memory_duplicated_event_ids,
            mut in_store_duplicated_event_ids,
            non_empty_all_duplicates: mut all_duplicates,
        } = filter_duplicate_events(
            &self.state.own_user_id,
            &self.store,
            LinkedChunkId::Room(&self.state.room_id),
            &self.state.room_linked_chunk,
            timeline.events,
        )
        .await?;

        let from_send_queue = events.iter().any(|event| event.waiting_on_remote_echo);
        let looks_again = mem::take(&mut self.state.only_looks_again);

        all_duplicates = all_duplicates
            && self.state.room_linked_chunk.stand_in_this_order(
                events.iter(),
                &[&in_memory_duplicated_event_ids, &in_store_duplicated_event_ids],
            );

        // Sync was faster than the send response: keep its copy, which is the
        // authoritative one.
        events.retain(|event| {
            !event.waiting_on_remote_echo
                || !in_memory_duplicated_event_ids
                    .iter()
                    .chain(&in_store_duplicated_event_ids)
                    .any(|(event_id, _)| event.event_id() == Some(event_id))
        });
        let is_in_batch =
            |event_id: &OwnedEventId| events.iter().any(|event| event.event_id() == Some(event_id));
        in_memory_duplicated_event_ids.retain(|(event_id, _)| is_in_batch(event_id));
        in_store_duplicated_event_ids.retain(|(event_id, _)| is_in_batch(event_id));

        // If the timeline isn't limited, and we already knew about some past
        // events, then this definitely knows what the timeline head is (either
        // we know about all the events persisted in storage, or we have a gap
        // somewhere). In this case, we can ditch the previous-batch token,
        // which is an optimization to avoid unnecessary future back-pagination
        // requests.
        //
        // We can also ditch it if we knew about all the events that came from
        // sync, namely, they were all deduplicated. In this case, using the
        // previous-batch token would only result in fetching other events we
        // knew about. This is slightly incorrect in the presence of network
        // splits, but this has shown to be Good Enough™.
        if !timeline.limited && self.state.room_linked_chunk.events().next().is_some()
            || all_duplicates
        {
            prev_batch_token = None;
        }

        let has_new_gap = prev_batch_token.is_some();

        // Not part of the upstream SDK: where the gap begins.
        let last_before = has_new_gap
            .then(|| self.state.room_linked_chunk.revents())
            .into_iter()
            .flatten()
            .filter(|(_, event)| !event.waiting_on_remote_echo)
            .filter_map(|(_, event)| event.event_id())
            .find(|event_id| !events.iter().any(|event| event.event_id() == Some(event_id)))
            .map(ToOwned::to_owned);

        // Not part of the upstream SDK: this answer left the server before our
        // newest events got there, and what comes before it is missing. They
        // were sent after all that it tells, so they go behind it. In front of
        // the gap they would be gone from the screen until the next sync.
        if has_new_gap
            && !from_send_queue
            && let Some(newest) = events.last().and_then(|event| event.timestamp())
        {
            for (position, event_id, event) in self.send_queue_events_after_last_gap() {
                if event.timestamp().is_some_and(|sent| sent > newest)
                    && !events.iter().any(|event| event.event_id() == Some(&event_id))
                {
                    in_memory_duplicated_event_ids.push((event_id, position));
                    events.push(event);
                }
            }
        }

        // Our sent events that sync hasn't returned yet are replaced in place
        // below instead of being removed.
        let mut send_queue_events = if has_new_gap || from_send_queue {
            Vec::new()
        } else {
            self.send_queue_events_after_last_gap()
        };

        // A sync built before the send response may miss our sent events, but
        // the next one can't, since syncs are handled one after the other. Stop
        // waiting for the ones missed twice: sync won't return them, e.g. they
        // were skipped by a gappy sync.
        let mut missed_twice = Vec::new();

        // Not part of the upstream SDK: whoever looks at a known event again brings no
        // answer of the server, and misses nothing.
        if !from_send_queue && !looks_again {
            let missed_once = mem::take(&mut self.state.send_queue_events_missed_by_sync);

            send_queue_events.retain(|(position, event_id, event)| {
                if events.iter().any(|event| event.event_id() == Some(event_id)) {
                    true
                } else if missed_once.contains(event_id) {
                    missed_twice.push((*position, event.clone()));
                    false
                } else {
                    self.state.send_queue_events_missed_by_sync.push(event_id.clone());
                    true
                }
            });

            for (position, mut event) in missed_twice.iter().cloned() {
                event.waiting_on_remote_echo = false;
                self.state
                    .room_linked_chunk
                    .replace_event_at(position, event)
                    .expect("a send queue event must exist at its position");
            }
        }

        let is_send_queue_event =
            |event_id: &OwnedEventId| send_queue_events.iter().any(|(_, id, _)| id == event_id);
        let sync_has_send_queue_events = in_memory_duplicated_event_ids
            .iter()
            .any(|(event_id, _)| is_send_queue_event(event_id));
        in_memory_duplicated_event_ids.retain(|(event_id, _)| !is_send_queue_event(event_id));

        if all_duplicates && !sync_has_send_queue_events && missed_twice.is_empty() {
            // No new events, none of our sent events returned or given up on,
            // and no gap (per the previous check), thus no need to change the
            // room state. We're done!
            //
            // We might have a new read receipt, though! If that's the case,
            // handle it for unread counts tracking.
            //
            // Post-process the ephemeral events.
            self.post_process_upserted_events(empty(), read_receipt_event.as_ref()).await?;

            // Not part of the upstream SDK: the app can be closed after new
            // events were stored and before their redactions were applied.
            // Then they arrive once more, and this is the last chance.
            for event in &events {
                self.maybe_apply_new_redaction(event).await?;
            }
            self.redact_as_these(&events).await?;
            let timeline_event_diffs = self.room_linked_chunk.updates_as_vector_diffs();

            return Ok((false, timeline_event_diffs));
        }

        // If we've never waited for an initial previous-batch token, and we've
        // now inserted a gap, no need to wait for a previous-batch token later.
        if !self.state.waited_for_initial_prev_token && has_new_gap {
            self.state.waited_for_initial_prev_token = true;
        }

        if !from_send_queue {
            self.add_what_was_left_out(
                &mut events,
                &mut in_memory_duplicated_event_ids,
                &mut in_store_duplicated_event_ids,
                None,
            )
            .await?;
        }

        // Remove the old duplicated events.
        //
        // We don't have to worry the removals can change the position of the
        // existing events, because we are pushing all _new_ `events` at the
        // back, or before our send queue events.
        self.remove_events(in_memory_duplicated_event_ids, in_store_duplicated_event_ids).await?;

        if send_queue_events.is_empty() {
            self.state.room_linked_chunk.push_live_events(
                prev_batch_token.map(|prev_token| Gap { token: prev_token }),
                &events,
            );
        } else {
            self.insert_live_events_before_send_queue_events(&events);
        }

        // Update the store.
        self.propagate_changes().await?;

        // Not part of the upstream SDK, which has no such queue. Before anything else can fail: the
        // gap is stored by now, and if this answer comes once more, it brings nothing new.
        if let Some(event_id) = last_before
            && let Some(queue) = &self.state.back_pagination_queue
        {
            queue.fill_gap(&self.state.room_id, &event_id);
        }

        // Post-process newly inserted events. If that fails, the same answer comes again.
        let processed =
            self.post_process_upserted_events(events.iter(), read_receipt_event.as_ref()).await;

        if timeline.limited && has_new_gap {
            // If there was a previous batch token for a limited timeline,
            // unload the chunks so it only contains the last one; otherwise,
            // there might be a valid gap in between, and observers may not
            // render it (yet).
            //
            // We must do this _after_ persisting these events to storage.
            // Not part of the upstream SDK: what was counted until now stays, until the events
            // in the gap are there and can be counted too.
            let unread = self.state.all_unread().await;
            self.shrink_to_last_reloaded_chunk().await?;
            self.state.unread_before = unread
                .and_then(|unread| self.state.unread_out_of_memory(&unread))
                .map(UnreadBefore::with_gap);
            self.state.asked_for_unread = None;
        }

        processed?;

        let timeline_event_diffs = self.room_linked_chunk.updates_as_vector_diffs();
        note_shape(&self.state.room_id, &self.state.room_linked_chunk);

        Ok((has_new_gap, timeline_event_diffs))
    }

    // --------------------------------------------
    //
    // ## Utility methods

    /// Our sent events that sync hasn't returned yet, oldest first.
    ///
    /// Only the ones after the last gap count: sync won't return the ones
    /// before it. And since events from sync go before them, there are none
    /// before an event from someone else.
    fn send_queue_events_after_last_gap(&self) -> Vec<(Position, OwnedEventId, Event)> {
        let own_user_id = &self.state.own_user_id;

        let mut send_queue_events = self
            .state
            .room_linked_chunk
            .rchunks()
            .map_while(|chunk| match chunk.content() {
                ChunkContent::Items(events) => Some((chunk.identifier(), events)),
                ChunkContent::Gap(_) => None,
            })
            .flat_map(|(chunk_identifier, events)| {
                events
                    .iter()
                    .enumerate()
                    .rev()
                    .map(move |(index, event)| (Position::new(chunk_identifier, index), event))
            })
            .take_while(|(_, event)| event.sender().as_ref() == Some(own_user_id))
            .filter(|(_, event)| event.waiting_on_remote_echo)
            .filter_map(|(position, event)| {
                Some((position, event.event_id()?.to_owned(), event.clone()))
            })
            .collect::<Vec<_>>();

        send_queue_events.reverse();
        send_queue_events
    }

    /// Insert events from sync while some of our sent events haven't been
    /// returned by sync yet.
    ///
    /// The ones sync returns are replaced in place. The others go before the
    /// first one sync hasn't returned yet, so they stay at the back.
    ///
    /// Not part of the upstream SDK: only those that were sent after what sync
    /// has returned count for that. An older one can wait for a sync that
    /// won't come, because it fell into a gap. Whatever follows in this sync
    /// stands behind the returned ones, and not in front of the older one.
    fn insert_live_events_before_send_queue_events(&mut self, events: &[Event]) {
        // Positions may have changed since the duplicated events were removed.
        let send_queue_events = self.send_queue_events_after_last_gap();
        let mut returned = 0;
        let mut replacements = Vec::new();
        let mut insertions: Vec<(Option<Position>, Vec<Event>)> = Vec::new();

        for event in events {
            if let Some(index) = send_queue_events
                .iter()
                .position(|(_, event_id, _)| event.event_id() == Some(event_id))
            {
                let (position, ..) = &send_queue_events[index];
                replacements.push((*position, event.clone()));
                returned = returned.max(index + 1);
            } else {
                let anchor = send_queue_events.get(returned).map(|(position, ..)| *position);

                match insertions.last_mut() {
                    Some((last_anchor, group)) if *last_anchor == anchor => {
                        group.push(event.clone())
                    }
                    _ => insertions.push((anchor, vec![event.clone()])),
                }
            }
        }

        let linked_chunk = &mut self.state.room_linked_chunk;

        // Replacing doesn't move any event.
        for (position, event) in replacements {
            linked_chunk
                .replace_event_at(position, event)
                .expect("a send queue event must exist at its position");
        }

        // Insert from the back, so that the positions before stay valid.
        for (anchor, group) in insertions.into_iter().rev() {
            match anchor {
                Some(position) => linked_chunk
                    .insert_events_at(position, group)
                    .expect("a send queue event must exist at its position"),
                None => linked_chunk.push_live_events(None, &group),
            }
        }
    }

    /// Post-process newly inserted or updated events.
    pub(super) async fn post_process_upserted_events<'i, I>(
        &mut self,
        events: I,
        receipt_event: Option<&ReceiptEventContent>,
    ) -> Result<(), EventCacheError>
    where
        I: Iterator<Item = &'i Event>,
    {
        #[cfg(feature = "e2e-encryption")]
        let room: Option<crate::Room> = self.state.weak_room.get();

        let mut redacted = Ok(());
        for event in events {
            // Handle redaction. One that fails doesn't keep the others from it.
            if let Err(error) = self.maybe_apply_new_redaction(event).await {
                redacted = Err(error);
            }

            #[cfg_attr(not(feature = "e2e-encryption"), allow(unused_mut))]
            if let Some(mut bundled_thread) = event.bundled_latest_thread_event() {
                // Attempt to decrypt the bundled thread event in place. No-op
                // if unencrypted or we know concretely why it
                // can't be decrypted.
                #[cfg(feature = "e2e-encryption")]
                redecryptor::try_decrypt_in_place(&mut bundled_thread, room.as_ref()).await;
                #[cfg(feature = "post-quantum")]
                let Some(bundled_thread) = (match &room {
                    Some(room) => {
                        let bundled_thread = vec![bundled_thread];
                        keep_known_events(room, &self.store, bundled_thread).await?.pop()
                    }
                    None => None,
                }) else {
                    continue;
                };
                self.save_events([bundled_thread]).await?;
            }
        }

        self.update_read_receipts(receipt_event).await?;

        redacted
    }

    /// Update read receipts for all events in the room, based on the current
    /// state of the in-memory linked chunk.
    pub async fn update_read_receipts(
        &mut self,
        receipt_event: Option<&ReceiptEventContent>,
    ) -> Result<(), EventCacheError> {
        let Some(room) = self.state.weak_room.get() else {
            debug!("can't update read receipts: client's closing");
            return Ok(());
        };

        let prev_read_receipts = room.read_receipts().clone();
        let mut read_receipts = prev_read_receipts.clone();

        let client = room.client();
        /// With each message in a busy group that nobody reads, up to twenty pieces
        /// of its history would be loaded again, and go out of memory again.
        const ASKS_AGAIN: Duration = Duration::from_secs(60);

        let may_ask = {
            let just_asked =
                self.state.asked_for_unread.is_some_and(|asked| asked.elapsed() < ASKS_AGAIN);
            let has_gap = self.state.unread_before.as_ref().is_some_and(UnreadBefore::has_gap);
            let may_ask = !(just_asked && has_gap);
            if may_ask && has_gap {
                self.state.asked_for_unread = Some(Instant::now());
            }
            may_ask
        };
        let event_filter = RoomReadReceiptEventFilter::new(&self.state, &client);

        compute_unread_counts(
            &self.state.own_user_id,
            receipt_event,
            &self.state.room_linked_chunk,
            &event_filter,
            &mut read_receipts,
            // Nothing has to be loaded to count what was counted before.
            self.state.back_pagination_queue.as_ref().filter(|_| {
                receipt_event.is_some()
                    || !prev_read_receipts.pending.is_empty()
                    || may_ask
                        && !self
                            .state
                            .unread_before
                            .as_ref()
                            .is_some_and(|before| before.fits(&self.state.room_linked_chunk))
            }),
        )
        .await;

        if UnreadBefore::is_needless(&self.state.room_linked_chunk, &read_receipts)
            || self.state.unread_before.as_ref().is_some_and(|before| {
                !before.add_to(
                    &self.state.own_user_id,
                    &self.state.room_linked_chunk,
                    &event_filter,
                    &mut read_receipts,
                )
            })
        {
            self.state.unread_before = None;
        }

        if prev_read_receipts != read_receipts {
            // The read receipt has changed! Do a little dance to update the
            // `RoomInfo` in the state store, and then in the room itself, so
            // that observers can be notified of the change.
            let result = room
                .update_and_save_room_info(|mut room_info| {
                    room_info.set_read_receipts(read_receipts);
                    (room_info, RoomInfoNotableUpdateReasons::READ_RECEIPT)
                })
                .await;

            if let Err(error) = result {
                error!(room_id = ?room.room_id(), ?error, "Failed to save the changes");
            }
        }

        Ok(())
    }

    /// Not part of the upstream SDK: forget how many were unread before the room
    /// was shrunk. They are loaded and counted once more.
    pub fn count_all_again(&mut self) {
        self.state.unread_before = None;
    }

    /// Not part of the upstream SDK: an event that isn't in memory is about to be
    /// replaced, for example because someone deleted it. If it was counted as
    /// unread before the room was shrunk, it may not count any more.
    async fn correct_unread_before(&mut self, new: &Event) -> Result<(), EventCacheError> {
        let (Some(_), Some(room), Some(event_id)) =
            (&self.state.unread_before, self.state.weak_room.get(), new.event_id())
        else {
            return Ok(());
        };
        let Some((_, old)) = self.find_event(event_id).await? else { return Ok(()) };

        // Events that were read long ago aren't among the counted ones. Where it stands
        // isn't known without loading everything in between, so go by the time.
        if let Some(read) = room.read_receipts().latest_active
            && let Some((_, read)) = self.find_event(&read.event_id).await?
            && old.timestamp() <= read.timestamp()
        {
            return Ok(());
        }

        let client = room.client();
        let event_filter = RoomReadReceiptEventFilter::new(&self.state, &client);
        let user_id = self.state.own_user_id.clone();
        let changed = UnreadBefore::change(&user_id, &event_filter, &old, new);
        if let Some(before) = &mut self.state.unread_before {
            before.take_off(&changed);
        }

        Ok(())
    }

    /// Replaces a single event, be it saved in memory or in the store.
    ///
    /// If it was saved in memory, this will emit a notification to observers
    /// that a single item has been replaced. Otherwise, such a notification is
    /// not emitted, because observers are unlikely to observe the store updates
    /// directly.
    pub async fn replace_event_at(
        &mut self,
        location: EventLocation,
        event: Event,
    ) -> Result<(), EventCacheError> {
        match location {
            EventLocation::Memory(position) => {
                // Not part of the upstream SDK: it can have been counted before it was loaded
                // once more.
                if let Some(before) = &self.state.unread_before
                    && let Some(event_id) = event.event_id()
                    && before.holds(&self.state.room_linked_chunk, event_id)
                {
                    self.correct_unread_before(&event).await?;
                }
                self.state
                    .room_linked_chunk
                    .replace_event_at(position, event)
                    .expect("should have been a valid position of an item");
                // We just changed the in-memory representation; synchronize
                // this with the store.
                self.propagate_changes().await?;
            }
            EventLocation::Store => {
                self.correct_unread_before(&event).await?;
                self.save_events([event]).await?;
            }
        }

        Ok(())
    }

    /// If the given event is a redaction, try to retrieve the to-be-redacted
    /// event in the chunk, and replace it by the redacted form.
    #[instrument(skip_all)]
    pub(super) async fn maybe_apply_new_redaction(&mut self, event: &Event) -> Result<(), EventCacheError> {
        // Inside of the encryption it was never looked at whether it counts.
        if event.encryption_info().is_some() {
            return Ok(());
        }
        let Some(target_event_id) =
            extract_redaction_target(event.raw(), &self.room_version_rules.redaction)
        else {
            trace!("missing target event id from the redaction event");
            return Ok(());
        };

        self.redact_our_copy(&target_event_id, event.raw().cast_ref_unchecked()).await?;
        Ok(())
    }

    /// Not part of the upstream SDK: of events that we have already, only the
    /// news that they were redacted meanwhile counts.
    ///
    /// What is only in the store changes without anybody hearing of it. So
    /// whoever keeps more of these events, like their words for the search or
    /// their files, is told here.
    pub(in super::super::super) async fn redact_as_these(
        &mut self,
        events: &[Event],
    ) -> Result<(), EventCacheError> {
        let mut due = Vec::new();
        for event in events {
            let Some(event_id) = event.event_id() else { continue };
            let unsigned = event.raw().get_field::<serde_json::Value>("unsigned").ok().flatten();
            let Some(redaction) = unsigned.and_then(|mut all| Some(all.get_mut("redacted_because")?.take()))
            else {
                continue;
            };
            if let Ok(redaction) = ruma::serde::Raw::new(&redaction)
                && !redaction.json().get().eq("null")
                && let Some((_, here)) = self.find_event(event_id).await?
                && here.raw().deserialize().is_ok_and(|here| !here.is_redacted())
            {
                due.push((event_id.to_owned(), redaction));
            }
        }
        if due.is_empty() {
            return Ok(());
        }

        #[cfg(feature = "experimental-search")]
        self.linked_chunk_update_sender.will_store(&self.state.room_id, None).await;
        let mut news = Vec::new();
        let mut result = Ok(());
        for (event_id, redaction) in due {
            match self.redact_our_copy(&event_id, redaction.cast_ref_unchecked()).await {
                Ok(emptied) => news.extend(emptied.map(|emptied| (event_id, emptied))),
                // Whoever hears of the others can still do what follows from them.
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        #[cfg(feature = "experimental-search")]
        if news.is_empty() {
            self.linked_chunk_update_sender.stored_nothing(&self.state.room_id).await;
        } else {
            let own = self.state.own_user_id.clone();
            let news = news.into_iter().flat_map(|(event_id, emptied)| {
                let redaction = super::redaction_here(&event_id, &own);
                [Event::from_plaintext(redaction.cast_unchecked()), emptied]
            });
            self.linked_chunk_update_sender
                .send_to_search_index(self.state.room_id.clone(), news.collect());
        }
        result
    }

    /// Replace what we have of an event by its redacted form, if we knew about
    /// it. Returns that form if it's news.
    pub(super) async fn redact_our_copy(
        &mut self,
        target_event_id: &EventId,
        redaction: &ruma::serde::Raw<SyncRoomRedactionEvent>,
    ) -> Result<Option<Event>, EventCacheError> {
        let Some((location, mut target_event)) = self.find_event(target_event_id).await? else {
            trace!("redacted event is missing from the linked chunk");
            return Ok(None);
        };

        let target_event_raw = target_event.raw();

        // Don't redact already redacted events.
        if let Ok(deserialized) = target_event_raw.deserialize()
            && deserialized.is_redacted()
        {
            return Ok(None);
        }

        if let Some(redacted_event) =
            apply_redaction(target_event_raw, redaction, &self.room_version_rules.redaction)
        {
            // It's safe to cast `redacted_event` here:
            //
            // - either the event was an `AnyTimelineEvent` cast to
            //   `AnySyncTimelineEvent` when calling .raw(), so it's still one
            //   under the hood.
            // - or it wasn't, and it's a plain `AnySyncTimelineEvent` in this
            //   case.
            target_event.replace_raw(redacted_event.cast_unchecked());

            self.replace_event_at(location, target_event.clone()).await?;
            return Ok(Some(target_event));
        }

        Ok(None)
    }

    /// Try to locate the events in the linked chunk corresponding to the given
    /// list of resolved events, and replace them, while alerting observers
    /// about the update.
    #[cfg(feature = "e2e-encryption")]
    #[must_use = "Propagate `VectorDiff` updates via `TimelineVectorDiffs`"]
    pub(in super::super::super) async fn replace_in_memory_utds(
        &mut self,
        resolved_events: &[MaybeResolvedEvent],
    ) -> Result<Option<Vec<VectorDiff<Event>>>, EventCacheError> {
        Ok(if self.room_linked_chunk_mut().replace_utds(resolved_events) {
            // Drain the updates to the store, events have already been updated
            // with `save_events`!
            let _ = self.room_linked_chunk_mut().store_updates().take();

            self.post_process_upserted_events(
                resolved_events.iter().filter_map(|resolved_event| resolved_event.as_resolved()),
                // Read receipt events aren't encrypted, so we can't have
                // decrypted a new one here. As a result, we don't have any new
                // receipt events to post-process, so we can just pass `None`
                // here.
                //
                // Note: read receipts may be updated anyhow in the
                // post-processing step, as the redecryption may have decrypted
                // some events that don't count as unreads.
                None,
            )
            .await?;

            Some(self.room_linked_chunk_mut().updates_as_vector_diffs())
        } else {
            None
        })
    }

    /// Save events into the database, without notifying observers.
    pub async fn save_events(
        &mut self,
        events: impl IntoIterator<Item = Event>,
    ) -> Result<(), EventCacheError> {
        let store = self.store.clone();
        let room_id = self.state.room_id.clone();
        let events = events.into_iter().collect::<Vec<_>>();

        // Spawn a task so the save is uninterrupted by task cancellation.
        spawn(async move {
            for event in events {
                store.save_event(&room_id, event).await?;
            }
            super::Result::Ok(())
        })
        .await
        .expect("joining failed")?;

        Ok(())
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        EventCacheStoreLockGuard::is_dirty(&self.store)
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk_base::RoomState;
    use matrix_sdk_test::{TestRoom, User, async_test, event_factory::EventFactory};
    use ruma::event_id;

    use crate::test_utils::client::MockClientBuilder;

    #[async_test]
    async fn test_save_event() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id).sender(User::Default);
        let event_id = event_id!("$1");

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let event_cache = client.event_cache().unwrap();

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        room_event_cache
            .inner
            .state
            .write()
            .await
            .unwrap()
            .save_events([f.text_msg("hey there").event_id(event_id).into()])
            .await
            .unwrap();

        // Retrieving the event at the room-wide cache works.
        assert!(room_event_cache.find_event(event_id).await.unwrap().is_some());
    }
}
