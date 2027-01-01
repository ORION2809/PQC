// Copyright 2024 The Matrix.org Foundation C.I.C.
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

//! The [`RoomPagination`] type makes it possible to paginate a
//! [`RoomEventCache`].
//!
//! [`RoomEventCache`]: super::super::super::RoomEventCache

use std::{
    fmt,
    iter::empty,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use eyeball::{SharedObservable, Subscriber};
use futures_core::{Stream, ready};
use matrix_sdk_base::{
    event_cache::{Event, Gap},
    linked_chunk::{ChunkContent, LinkedChunkId},
};
use pin_project_lite::pin_project;
use ruma::{api::Direction, time::Instant};
use tracing::{error, trace};

#[cfg(feature = "post-quantum")]
use super::super::super::known_events::{keep_known_events, note_in_chat};
pub use super::super::pagination::PaginationStatus;
use super::{
    super::{
        super::{
            EventCacheError, EventsOrigin, Result, RoomEventCacheGenericUpdate,
            deduplicator::{DeduplicationOutcome, filter_duplicate_events},
            persistence::repair_order,
        },
        TimelineVectorDiffs,
        event_linked_chunk::AroundGap,
        pagination::{
            BackPaginationOutcome, LoadMoreEventsBackwardsOutcome, PaginatedCache, Pagination,
        },
    },
    RoomEventCacheInner, RoomEventCacheUpdate,
};
use crate::{event_cache::caches::pagination::SharedPaginationStatus, room::MessagesOptions};

pin_project! {
    /// A subscriber to a [`PaginationStatus`].
    ///
    /// This is a manual implementation of a map function on top of an internal
    /// type representing a [`PaginationStatus`].
    pub struct PaginationStatusSubscriber {
        #[pin]
        subscriber: Subscriber<SharedPaginationStatus>,
    }
}

#[cfg(not(tarpaulin_include))]
impl fmt::Debug for PaginationStatusSubscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaginationStatusSubscriber").finish_non_exhaustive()
    }
}

impl PaginationStatusSubscriber {
    fn map(from: SharedPaginationStatus) -> PaginationStatus {
        match from {
            SharedPaginationStatus::Idle { hit_timeline_start } => {
                PaginationStatus::Idle { hit_timeline_start }
            }
            SharedPaginationStatus::Paginating { .. } => PaginationStatus::Paginating,
        }
    }

    pub fn get(&self) -> PaginationStatus {
        Self::map(self.subscriber.get())
    }

    pub async fn next(&mut self) -> Option<PaginationStatus> {
        self.subscriber.next().await.map(Self::map)
    }

    pub fn next_now(&mut self) -> PaginationStatus {
        Self::map(self.subscriber.next_now())
    }
}

impl Stream for PaginationStatusSubscriber {
    type Item = PaginationStatus;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(ready!(self.project().subscriber.as_mut().poll_next(cx)).map(Self::map))
    }
}

/// An API object to run pagination queries on a [`RoomEventCache`].
///
/// Can be created with [`RoomEventCache::pagination()`].
///
/// [`RoomEventCache`]: super::super::super::RoomEventCache
/// [`RoomEventCache::pagination()`]: super::super::super::RoomEventCache::pagination
#[allow(missing_debug_implementations)]
#[derive(Clone)]
pub struct RoomPagination(Pagination<Arc<RoomEventCacheInner>>);

impl RoomPagination {
    /// Construct a new [`RoomPagination`].
    pub(super) fn new(cache: Arc<RoomEventCacheInner>) -> Self {
        Self(Pagination::new(cache))
    }

    /// Starts a back-pagination for the requested number of events.
    ///
    /// This automatically takes care of waiting for a pagination token from
    /// sync, if we haven't done that before.
    ///
    /// It will run multiple back-paginations until one of these two conditions
    /// is met:
    ///
    /// - either we've reached the start of the timeline,
    /// - or we've obtained enough events to fulfill the requested number of
    ///   events.
    pub async fn run_backwards_until(
        &self,
        num_requested_events: u16,
    ) -> Result<BackPaginationOutcome> {
        self.0.run_backwards_until(num_requested_events).await
    }

    /// Run a single back-pagination for the requested number of events.
    ///
    /// This automatically takes care of waiting for a pagination token from
    /// sync, if we haven't done that before.
    pub async fn run_backwards_once(&self, batch_size: u16) -> Result<BackPaginationOutcome> {
        self.0.run_backwards_once(batch_size).await
    }

    /// Returns a subscriber to the pagination status.
    pub fn status(&self) -> PaginationStatusSubscriber {
        PaginationStatusSubscriber { subscriber: self.0.cache.status().subscribe() }
    }

    #[cfg(test)]
    pub(super) async fn load_more_events_backwards(
        &self,
    ) -> Result<LoadMoreEventsBackwardsOutcome> {
        self.0.cache.load_more_events_backwards().await
    }
}

impl PaginatedCache for Arc<RoomEventCacheInner> {
    fn status(&self) -> &SharedObservable<SharedPaginationStatus> {
        &self.shared_pagination_status
    }

    async fn load_more_events_backwards(&self) -> Result<LoadMoreEventsBackwardsOutcome> {
        let mut state = self.state.write().await?;

        // If any in-memory chunk is a gap, don't load more events, and let the
        // caller resolve the gap.
        if let Some(prev_token) = state.room_linked_chunk().rgap().map(|gap| gap.token) {
            return Ok(LoadMoreEventsBackwardsOutcome::Gap {
                prev_token: Some(prev_token),
                waited_for_initial_prev_token: state.waited_for_initial_prev_token(),
            });
        }

        let prev_first_chunk = state.room_linked_chunk().first_chunk();

        // The first chunk is not a gap, we can load its previous chunk.
        let linked_chunk_id = LinkedChunkId::Room(&state.state.room_id);
        let new_first_chunk = match state
            .store
            .load_previous_chunk(linked_chunk_id, prev_first_chunk.identifier())
            .await
        {
            Ok(Some(new_first_chunk)) => {
                // All good, let's continue with this chunk.
                new_first_chunk
            }

            Ok(None) => {
                // If we never received events for this room, this means we've
                // never received a sync for that room, because every room must
                // have _at least_ a room creation event. Otherwise, we have
                // reached the start of the timeline.

                if state.room_linked_chunk().events().next().is_some() {
                    // If there's at least one event, this means we've reached
                    // the start of the timeline, since the chunk is fully
                    // loaded.
                    trace!("chunk is fully loaded and non-empty: reached_start=true");
                    return Ok(LoadMoreEventsBackwardsOutcome::StartOfTimeline);
                }

                // Otherwise, start back-pagination from the end of the room.
                return Ok(LoadMoreEventsBackwardsOutcome::Gap {
                    prev_token: None,
                    waited_for_initial_prev_token: state.waited_for_initial_prev_token(),
                });
            }

            Err(err) => {
                error!("error when loading the previous chunk of a linked chunk: {err}");

                // Upstream clears the storage for this room. See `repair_order`.
                let room_id = state.state.room_id.clone();
                repair_order(&state.store, LinkedChunkId::Room(&room_id), err.into()).await?;
                state.reload_from_store().await?;
                return Err(EventCacheError::PaginationStopped);
            }
        };

        let chunk_content = new_first_chunk.content.clone();

        // We've reached the start on disk, if and only if, there was no chunk
        // prior to the one we just loaded.
        //
        // This value is correct, if and only if, it is used for a chunk content
        // of kind `Items`.
        let reached_start = new_first_chunk.previous.is_none();

        if let Err(err) = state.room_linked_chunk_mut().insert_new_chunk_as_first(new_first_chunk) {
            error!("error when inserting the previous chunk into its linked chunk: {err}");

            // Upstream clears the storage for this room. See `repair_order`.
            let room_id = state.state.room_id.clone();
            repair_order(&state.store, LinkedChunkId::Room(&room_id), err.into()).await?;
            state.reload_from_store().await?;
            return Err(EventCacheError::PaginationStopped);
        }

        // ⚠️ Let's not propagate the updates to the store! We already have
        // these data in the store! Let's drain them.
        let _ = state.room_linked_chunk_mut().store_updates().take();

        // However, we want to get updates as `VectorDiff`s.
        let timeline_event_diffs = state.room_linked_chunk_mut().updates_as_vector_diffs();

        Ok(match chunk_content {
            ChunkContent::Gap(gap) => {
                trace!("reloaded chunk from disk (gap)");

                LoadMoreEventsBackwardsOutcome::Gap {
                    prev_token: Some(gap.token),
                    waited_for_initial_prev_token: state.waited_for_initial_prev_token(),
                }
            }

            ChunkContent::Items(events) => {
                trace!(?reached_start, "reloaded chunk from disk ({} items)", events.len());

                // Run the post-processing: no event, no receipt event, but a
                // new event might be acknowledged by a pending receipt, in that
                // case, we want to recompute the read receipts!
                state
                    .post_process_upserted_events(
                        // We don't want to post-process these events: they
                        // are coming from the cache, they have been
                        // post-processed already!
                        empty(),
                        // A back-pagination can't include new read receipt
                        // events, as those are ephemeral events not included in
                        // /messages responses, so we can safely set the receipt
                        // event to None here.
                        //
                        // Note: read receipts may be updated anyhow in the
                        // post-processing step, as the back-pagination may have
                        // revealed the event pointed to by the latest read
                        // receipt.
                        None,
                    )
                    .await?;

                // Send the diffs while the state lock is still held: the
                // indices they carry are only valid if no other change to the
                // linked chunk is sent before them.
                if !timeline_event_diffs.is_empty() {
                    state.update_sender.send(
                        RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                            diffs: timeline_event_diffs,
                            origin: EventsOrigin::Cache,
                        }),
                        Some(RoomEventCacheGenericUpdate { room_id: self.room_id.clone() }),
                    );
                }

                LoadMoreEventsBackwardsOutcome::Events { events, reached_start }
            }
        })
    }

    async fn mark_has_waited_for_initial_prev_token(&self) -> Result<()> {
        *self.state.write().await?.waited_for_initial_prev_token_mut() = true;

        Ok(())
    }

    async fn wait_for_prev_token(&self) {
        self.pagination_batch_token_notifier.notified().await
    }

    async fn paginate_backwards_with_network(
        &self,
        batch_size: u16,
        prev_token: &Option<String>,
    ) -> Result<Option<(Vec<Event>, Option<String>)>> {
        let Some(room) = self.weak_room.get() else {
            // The client is shutting down.
            return Ok(None);
        };

        let mut options = MessagesOptions::new(Direction::Backward).from(prev_token.as_deref());
        options.limit = batch_size.into();

        let response = room
            .messages(options)
            .await
            .map_err(|err| EventCacheError::PaginationError(Arc::new(err)))?;

        Ok(Some((response.chunk, response.end)))
    }

    async fn conclude_backwards_pagination_from_network(
        &self,
        events: Vec<Event>,
        prev_token: Option<String>,
        mut new_token: Option<String>,
    ) -> Result<Option<BackPaginationOutcome>> {
        let mut state = self.state.write().await?;
        super::state::note_news(&self.room_id, "older", new_token.is_some(), &events);

        #[cfg(feature = "post-quantum")]
        let events = {
            let Some(room) = self.weak_room.get() else {
                // The client is shutting down.
                return Ok(None);
            };
            let events = keep_known_events(&room, &state.store, events).await?;
            note_in_chat(&room, &events).await;
            events
        };

        // Check that the previous token still exists; otherwise it's a sign
        // that the room's timeline has been cleared.
        let prev_gap_id = if let Some(token) = prev_token {
            // Find the corresponding gap in the in-memory linked chunk.
            let gap_chunk_id = state.room_linked_chunk().chunk_identifier(|chunk| {
                    matches!(chunk.content(), ChunkContent::Gap(Gap { token: prev_token }) if *prev_token == token)
                });

            if gap_chunk_id.is_none() {
                // We got a previous-batch token from the linked chunk _before_
                // running the request, but it is missing _after_ completing the
                // request.
                //
                // It may be a sign the linked chunk has been reset, but it's
                // fine!
                return Ok(None);
            }

            gap_chunk_id
        } else {
            // Not part of the upstream SDK: a chat that nothing was known of was asked
            // for its newest events, and heard of them from sync before the answer got
            // here. The answer can end anywhere then. In front of what sync brought it
            // would hide the gap that lies there.
            let has_events = state.room_linked_chunk().events().next().is_some();
            let first_chunk = state.room_linked_chunk().first_chunk().identifier();

            if has_events
                && (state.room_linked_chunk().rgap().is_some()
                    || state
                        .store
                        .load_previous_chunk(LinkedChunkId::Room(&state.state.room_id), first_chunk)
                        .await?
                        .is_some())
            {
                return Ok(None);
            }

            if !has_events {
                state.state.began_with_an_answer_up_to =
                    events.first().and_then(|event| Some((event.event_id()?.to_owned(), Instant::now())));
            }

            None
        };

        // Not part of the upstream SDK: who was out of the room meanwhile never gets
        // the redactions themselves, and events that we know are ignored below.
        state.redact_as_these(&events).await?;

        let DeduplicationOutcome {
            all_events: mut events,
            mut in_memory_duplicated_event_ids,
            mut in_store_duplicated_event_ids,
            non_empty_all_duplicates: all_duplicates,
        } = filter_duplicate_events(
            &state.state.own_user_id,
            &state.store,
            LinkedChunkId::Room(&state.state.room_id),
            state.room_linked_chunk(),
            events,
        )
        .await?;

        // If not all the events have been back-paginated, we need to remove the
        // previous ones, otherwise we can end up with misordered events.
        //
        // Consider the following scenario:
        //
        // - sync returns [D, E, F]
        // - then sync returns [] with a previous batch token PB1, so the
        //   internal linked chunk state is [D, E, F, PB1].
        // - back-paginating with PB1 may return [A, B, C, D, E, F].
        //
        // Only inserting the new events when replacing PB1 would result in a
        // timeline ordering of [D, E, F, A, B, C], which is incorrect. So we do
        // have to remove all the events, in case this happens (see also #4746).

        let all_known = in_memory_duplicated_event_ids.len() + in_store_duplicated_event_ids.len()
            == events.len();
        let in_order = state.room_linked_chunk().stand_in_this_order(
            events.iter().rev(),
            &[&in_memory_duplicated_event_ids, &in_store_duplicated_event_ids],
        );
        let around_gap =
            prev_gap_id.zip(events.last()).map_or(AroundGap::Right, |(gap, oldest)| {
                state.room_linked_chunk().around_gap(gap, oldest, &in_memory_duplicated_event_ids)
            });
        let all_duplicates = all_known
            && in_order
            && match around_gap {
                AroundGap::Right => all_duplicates,
                AroundGap::RightAfterOlderOnes => true,
                AroundGap::Wrong => false,
            };

        if let Some(gap) = prev_gap_id
            && around_gap == AroundGap::RightAfterOlderOnes
            && !all_duplicates
        {
            // Not part of the upstream SDK: in the place of the gap, these
            // events would stand before older ones. The new ones among them go
            // next to those that we know.
            events.reverse();
            events = state
                .insert_next_to_known_events(
                    gap,
                    events,
                    in_memory_duplicated_event_ids,
                    in_store_duplicated_event_ids,
                )
                .await?;
            events.reverse();
            new_token = None;
        } else if !all_duplicates {
            events.reverse();
            state
                .add_what_was_left_out(
                    &mut events,
                    &mut in_memory_duplicated_event_ids,
                    &mut in_store_duplicated_event_ids,
                    prev_gap_id,
                )
                .await?;
            events.reverse();
            // Let's forget all the previous events.
            state
                .remove_events(in_memory_duplicated_event_ids, in_store_duplicated_event_ids)
                .await?;
        } else {
            // All new events are duplicated, they can all be ignored.
            events.clear();
            // The gap can be ditched too, as it won't be useful to backpaginate
            // any further.
            new_token = None;
        }

        if let Some(gap) = prev_gap_id {
            state.drop_needless_gaps_before(gap).await?;
        }

        // `/messages` has been called with `dir=b` (backwards), so the events
        // are in the inverted order; reorder them.
        let topo_ordered_events = events.iter().rev().cloned().collect::<Vec<_>>();

        let new_gap = new_token.as_ref().map(|prev_token| Gap { token: prev_token.clone() });
        let reached_start = state.room_linked_chunk_mut().push_backwards_pagination_events(
            prev_gap_id,
            new_gap,
            if around_gap == AroundGap::RightAfterOlderOnes { &[] } else { &topo_ordered_events },
        );

        // Update the store.
        state.propagate_changes().await?;
        super::state::note_shape(&self.room_id, state.room_linked_chunk());

        // Run the post-processing: new events have been inserted, no receipt
        // event, but a new event might be acknowledged by a pending receipt, in
        // that case, we want to recompute the read receipts!
        state
            .post_process_upserted_events(
                // We do want to post-processed these events: they are coming
                // from the network, they have NOT been post-processed already!
                topo_ordered_events.iter(),
                // A back-pagination can't include new read receipt events, as
                // those are ephemeral events not included in /messages
                // responses, so we can safely set the receipt event to None
                // here.
                //
                // Note: read receipts may be updated anyhow in the
                // post-processing step, as the back-pagination may have
                // revealed the event pointed to by the latest read receipt.
                None,
            )
            .await?;

        let timeline_event_diffs = state.room_linked_chunk_mut().updates_as_vector_diffs();

        if !timeline_event_diffs.is_empty() {
            self.update_sender.send(
                RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                    diffs: timeline_event_diffs,
                    origin: EventsOrigin::Pagination,
                }),
                Some(RoomEventCacheGenericUpdate { room_id: self.room_id.clone() }),
            );
        }

        Ok(Some(BackPaginationOutcome { events, reached_start, from_network: true }))
    }
}

impl fmt::Debug for RoomPagination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("RoomPagination").finish_non_exhaustive()
    }
}

/// Not part of the upstream SDK: a server that has everything, and a device
/// that hears of it in every odd way that the protocol allows. In the end, it
/// must have everything too, in the same order.
#[cfg(all(test, not(target_family = "wasm")))]
mod every_way_to_hear_of_events {
    use matrix_sdk_base::{
        RoomState, deserialized_responses::TimelineEvent,
        event_cache::store::ControlledMemoryStore, store::StoreConfig, sync::Timeline,
    };
    use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
    use matrix_sdk_test::{async_test, event_factory::EventFactory};
    use ruma::{EventId, MilliSecondsSinceUnixEpoch, RoomId, UInt, UserId, user_id};

    use super::{
        super::{
            super::{
                EventsOrigin, TimelineVectorDiffs, read_receipts::MaybeReceiptEventContent,
                states::ReloadPreprocessing,
            },
            RoomEventCache, RoomEventCacheUpdate, Subscriber,
        },
        LoadMoreEventsBackwardsOutcome, PaginatedCache,
    };
    use crate::{Client, event_cache::EventCacheError, test_utils::client::MockClientBuilder};

    struct Dice(u64);

    impl Dice {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % end
        }
    }

    struct Server<'a> {
        room_id: &'a RoomId,
        seed: u64,
        events: Vec<TimelineEvent>,
        /// Whether our user has blocked somebody. What that person wrote is left
        /// out then, though it counts as told.
        blocks: bool,
    }

    fn others() -> [&'static UserId; 3] {
        [user_id!("@other:localhost"), user_id!("@one:localhost"), user_id!("@more:localhost")]
    }

    /// Somebody has the chat open, and gets only what has changed in it.
    struct Reader(eyeball_im::Vector<TimelineEvent>, Subscriber<RoomEventCacheUpdate>);

    impl Reader {
        fn ids(&mut self) -> Vec<String> {
            while let Ok(update) = self.1.try_recv() {
                if let RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                    diffs, ..
                }) = update
                {
                    diffs.into_iter().for_each(|diff| diff.apply(&mut self.0));
                }
            }
            self.0.iter().map(|event| number_of(event).to_owned()).collect()
        }
    }

    fn blocked() -> &'static UserId {
        user_id!("@blocked:localhost")
    }

    impl Server<'_> {
        fn is_told(&self, event: &TimelineEvent) -> bool {
            !self.blocks || event.sender().as_deref() != Some(blocked())
        }

        fn takes(&mut self, sender: &UserId) -> TimelineEvent {
            let n = self.events.len() + 1;
            let event = self.event(sender, n, n as u64 * 1000);
            self.events.push(event.clone());
            event
        }

        fn event(&self, sender: &UserId, n: usize, at: u64) -> TimelineEvent {
            EventFactory::new()
                .room(self.room_id)
                .sender(sender)
                .text_msg(format!("{n}"))
                .event_id(&EventId::parse(format!("${n} {}", self.seed)).unwrap())
                .server_ts(MilliSecondsSinceUnixEpoch(UInt::new(at).unwrap()))
                .into_event()
        }

        /// All that is new since the last answer, or only the newest of it. An answer for a chat
        /// that was opened has the newest events whether they're new or not.
        fn syncs(&self, position: usize, limit: usize, opened: bool) -> Option<Timeline> {
            let end = self.events.len();
            let first = end.saturating_sub(limit);
            let (start, limited) =
                if opened { (first, first > 0) } else { (first.max(position), first > position) };
            (start < end).then(|| Timeline {
                limited,
                prev_batch: Some(start.to_string()),
                events: self.events[start..end]
                    .iter()
                    .filter(|event| self.is_told(event))
                    .cloned()
                    .collect(),
            })
        }

        fn tells_before(&self, token: usize, limit: usize) -> (Vec<TimelineEvent>, Option<String>) {
            let start = token.saturating_sub(limit);
            let events = self.events[start..token].iter().rev();
            let events = events.filter(|event| self.is_told(event)).cloned().collect();
            (events, (start > 0).then(|| start.to_string()))
        }
    }

    async fn hears(cache: &RoomEventCache, timeline: Timeline) {
        try_to_hear(cache, timeline).await.unwrap();
    }

    async fn try_to_hear(cache: &RoomEventCache, timeline: Timeline) -> Result<(), EventCacheError> {
        cache
            .handle_joined_room_update(
                timeline,
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
    }

    fn number_of(event: &TimelineEvent) -> &str {
        event.event_id().unwrap().as_str()[1..].split(' ').next().unwrap()
    }

    async fn ids(cache: &RoomEventCache) -> Vec<String> {
        let events = cache.events().await.unwrap();
        events.iter().map(|event| number_of(event).to_owned()).collect()
    }

    /// What came of it, and what happened, when that isn't right.
    ///
    /// With a `disk`, a write to it fails now and then. The answer of the server
    /// comes again after that.
    async fn one_life(
        client: &Client,
        seed: u64,
        disk: Option<&ControlledMemoryStore>,
        blocking: bool,
    ) -> Option<String> {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..5 {
            dice.below(2);
        }
        let room_id = &*RoomId::parse(format!("!r{seed}{blocking}:localhost")).unwrap();
        let me = client.user_id().unwrap().to_owned();
        client.base_client().get_or_create_room(room_id, RoomState::Joined);
        let (cache, _drop_handles) = client.event_cache().unwrap().room(room_id).await.unwrap();

        let mut server = Server { room_id, seed, events: Vec::new(), blocks: false };
        let mut story = Vec::new();
        // How far the last answer went that got here.
        let mut position = 0;
        // Ours that the server has, and hasn't said so yet.
        let mut unconfirmed: Vec<TimelineEvent> = Vec::new();
        let mut answer: Option<(usize, Option<Timeline>)> = None;
        let mut page: Option<(Option<String>, Vec<TimelineEvent>, Option<String>)> = None;
        let mut reader: Option<Reader> = None;
        let steps = 4 + dice.below(24);

        // A piece of a chat holds 128 events. Some begin close to the end of one.
        if disk.is_some() && dice.below(2) == 0 {
            for _ in 0..(110 + dice.below(24)) {
                server.takes(others()[dice.below(3)]);
            }
            position = server.events.len();
            story.push(format!("begins with {position}"));
            hears(&cache, server.syncs(0, position, false).unwrap()).await;
        }

        for _ in 0..steps {
            if let Some(disk) = disk {
                let good = (dice.below(4) == 0).then(|| dice.below(4));
                if let Some(good) = good {
                    story.push(format!("the disk fails after {good} writes"));
                }
                disk.fail_one_write_after(good);
            }
            if blocking {
                if dice.below(5) == 0 {
                    server.blocks = !server.blocks;
                    story.push(format!("somebody is blocked: {}", server.blocks));
                }
                if dice.below(2) == 0 {
                    server.takes(blocked());
                    story.push(format!("they write {}", server.events.len()));
                }
            }
            match dice.below(12) {
                0..=2 => {
                    let count = 1 + dice.below(4);
                    story.push(format!("others write {count}"));
                    for _ in 0..count {
                        server.takes(others()[dice.below(3)]);
                    }
                }
                3 | 4 => {
                    server.takes(&me);
                    let n = server.events.len();
                    // Our copy has the time at which the answer was here. On a slow line others
                    // have written by then.
                    let late = dice.below(4) as u64 * 1000 + 500;
                    story.push(format!("I send {n}, and it takes {late}"));
                    unconfirmed.push(server.event(&me, n, n as u64 * 1000 + late));
                }
                5 | 6 if !unconfirmed.is_empty() => {
                    let event = unconfirmed.remove(0);
                    story.push(format!("I know I sent {}", number_of(&event)));
                    let result = cache.insert_sent_event_from_send_queue(event).await;
                    if disk.is_some() && result.is_err() {
                        story.push("it isn't saved".to_owned());
                    } else {
                        result.unwrap();
                    }
                }
                7 if answer.is_none() => {
                    let (limit, opened) = ([1, 3, 3, 5][dice.below(4)], dice.below(4) == 0);
                    story.push(format!(
                        "server answers up to {} from {position}, {limit} at most{}",
                        server.events.len(),
                        if opened { ", opened" } else { "" }
                    ));
                    answer = Some((server.events.len(), server.syncs(position, limit, opened)));
                }
                8 | 9 if answer.is_some() => {
                    let (end, timeline) = answer.take().unwrap();
                    if dice.below(5) == 0 {
                        story.push("the answer gets lost".to_owned());
                    } else {
                        story.push(format!("the answer up to {end} is here"));
                        let again = timeline.clone();
                        let result = match timeline {
                            Some(timeline) => try_to_hear(&cache, timeline).await,
                            None => Ok(()),
                        };
                        if disk.is_some() && result.is_err() {
                            story.push("it isn't saved".to_owned());
                            answer = Some((end, again));
                        } else {
                            result.unwrap();
                            position = end;
                        }
                    }
                }
                10 if page.is_none() => {
                    // An answer can be longer than all that sync told since, and go on into an
                    // older gap.
                    let limit = if dice.below(3) == 0 { 6 + dice.below(12) } else { 2 + dice.below(4) };
                    page = ask(&cache, &server, limit).await;
                    story.push(format!(
                        "asked for older ones: {:?}",
                        page.as_ref().map(|(from, events, _)| (from, events.len()))
                    ));
                }
                10 | 11 if page.is_some() => {
                    story.push("the older ones are here".to_owned());
                    let (from, events, next) = page.take().unwrap();
                    let result = cache
                        .inner
                        .conclude_backwards_pagination_from_network(events, from, next)
                        .await;
                    if disk.is_some() && result.is_err() {
                        story.push("they aren't saved".to_owned());
                    } else {
                        result.unwrap();
                    }
                }
                11 => {
                    story.push("the memory is emptied".to_owned());
                    let mut state = cache.inner.state.write().await.unwrap();
                    let diffs = state.reload(ReloadPreprocessing::None).await.unwrap();
                    state.update_sender.send(
                        RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                            diffs,
                            origin: EventsOrigin::Cache,
                        }),
                        None,
                    );
                }
                _ => {}
            }
            let now = ids(&cache).await;
            story.push(format!("   {}", now.join(" ")));
            if reader.is_none() && dice.below(5) == 0 {
                story.push("somebody opens the chat".to_owned());
                let (events, news) = cache.subscribe().await.unwrap();
                reader = Some(Reader(events.into_iter().collect(), news));
            }
            if let Some(reader) = &mut reader {
                let (now, sees) = (ids(&cache).await, reader.ids());
                // What wasn't saved in the last step is told with the next one.
                let saved = !story[story.len().saturating_sub(3)..].iter().any(|said| said.contains(" saved"));
                if sees != now && saved {
                    return Some(format!(
                        "MISSING for the reader, seed {seed}\n{}\n=> {}",
                        story.join("\n"),
                        sees.join(" ")
                    ));
                }
            }
        }

        if let Some(disk) = disk {
            disk.fail_one_write_after(None);
        }
        for event in unconfirmed {
            cache.insert_sent_event_from_send_queue(event).await.unwrap();
        }
        story.push(format!("   {}", ids(&cache).await.join(" ")));
        for (end, timeline) in answer.into_iter().chain([(server.events.len(), None)]) {
            let timeline = timeline.or_else(|| server.syncs(position, 20, false));
            position = end;
            if let Some(timeline) = timeline {
                hears(&cache, timeline).await;
                story.push(format!("the answer up to {end} is here"));
            }
            story.push(format!("   {}", ids(&cache).await.join(" ")));
        }

        // The newest one is on the screen before anyone asks for older ones.
        let theirs = |n: &String| {
            let event = &server.events[n.parse::<usize>().unwrap() - 1];
            event.sender().as_deref() == Some(blocked())
        };
        let newest = Some(server.events.len()).filter(|n| *n > 0).map(|n| n.to_string());
        let newest = newest.filter(|n| !theirs(n));
        let before = ids(&cache).await;
        let hidden = newest.is_some_and(|newest| !before.contains(&newest));

        let mut reached = false;
        for _ in 0..200 {
            match cache.inner.load_more_events_backwards().await.unwrap() {
                LoadMoreEventsBackwardsOutcome::StartOfTimeline => reached = true,
                LoadMoreEventsBackwardsOutcome::Events { reached_start, .. } => {
                    reached = reached_start;
                }
                LoadMoreEventsBackwardsOutcome::Gap { prev_token, .. } => {
                    let from = prev_token.as_ref().map(|token| token.parse().unwrap());
                    let (events, next) =
                        server.tells_before(from.unwrap_or(server.events.len()), 4);
                    cache
                        .inner
                        .conclude_backwards_pagination_from_network(events, prev_token, next)
                        .await
                        .unwrap();
                }
            }
            if reached {
                break;
            }
        }

        // Nobody has to know what a blocked person wrote. Whoever knows it has it in its place.
        let has = ids(&cache).await;
        let should = (1..=server.events.len())
            .map(|n| n.to_string())
            .filter(|n| !theirs(n) || has.contains(n))
            .collect::<Vec<_>>();
        (hidden || has != should).then(|| {
            let missing = should.iter().any(|one| !has.contains(one));
            format!(
                "{} seed {seed}, hidden: {hidden}, start reached: {reached}\n{}\n=> {}",
                if hidden || missing { "MISSING" } else { "ORDER" },
                story.join("\n"),
                has.join(" ")
            )
        })
    }

    async fn ask(
        cache: &RoomEventCache,
        server: &Server<'_>,
        limit: usize,
    ) -> Option<(Option<String>, Vec<TimelineEvent>, Option<String>)> {
        let outcome = cache.inner.load_more_events_backwards().await.unwrap();
        let LoadMoreEventsBackwardsOutcome::Gap { prev_token, .. } = outcome else { return None };
        let from = prev_token.as_ref().map(|token| token.parse().unwrap());
        let (events, next) = server.tells_before(from.unwrap_or(server.events.len()), limit);
        Some((prev_token, events, next))
    }

    #[async_test]
    async fn test_nothing_is_missing_and_nothing_moves() {
        // `SEED=1000 LIVES=600` looks at others.
        let number = |name| std::env::var(name).ok().and_then(|number| number.parse::<u64>().ok());
        let seeds = match (number("SEED"), number("LIVES")) {
            (None, None) => (0..120).chain([257, 1678]).collect::<Vec<_>>(),
            (from, lives) => {
                let from = from.unwrap_or_default();
                (from..from + lives.unwrap_or(100)).collect()
            }
        };
        let lives = seeds.len();
        // Half of them with the store that the app uses.
        let files = tempfile::tempdir().unwrap();
        let clients = [
            MockClientBuilder::new(None).build().await,
            MockClientBuilder::new(None)
                .on_builder(|builder| builder.sqlite_store(files.path(), None))
                .build()
                .await,
        ];
        let disk = ControlledMemoryStore::new();
        let store = StoreConfig::new(CrossProcessLockConfig::SingleProcess)
            .event_cache_store(disk.clone());
        let with_a_bad_disk = MockClientBuilder::new(None)
            .on_builder(|builder| builder.store_config(store))
            .build()
            .await;
        let mut wrong = Vec::new();
        for seed in seeds {
            wrong.extend(one_life(&clients[seed as usize / 2 % 2], seed, None, false).await);
            wrong.extend(one_life(&with_a_bad_disk, seed, Some(&disk), false).await);
            wrong.extend(one_life(&clients[seed as usize / 2 % 2], seed, None, true).await);
        }
        wrong.sort_by_key(|story| story.len());
        let missing = wrong.iter().filter(|story| story.starts_with("MISSING")).count();
        let first = wrong.iter().find(|story| story.starts_with("MISSING"));
        assert!(
            wrong.is_empty(),
            "{} of {lives} wrong, {missing} with something missing\n{}\n\n{}",
            wrong.len(),
            first.map(String::as_str).unwrap_or_default(),
            wrong
                .iter()
                .filter(|story| story.starts_with("ORDER"))
                .take(3)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
    }

    /// Something can be told of a room with no way back to what was before it,
    /// by the server or on this device. What the reader has stays there then.
    #[async_test]
    async fn test_what_is_told_with_no_way_back_takes_nothing_away() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = ruma::room_id!("!room:localhost");
        client.base_client().get_or_create_room(room_id, RoomState::Joined);
        let (cache, _drop_handles) = client.event_cache().unwrap().room(room_id).await.unwrap();

        let mut server = Server { room_id, seed: 1, events: Vec::new(), blocks: false };
        for _ in 0..4 {
            server.takes(user_id!("@other:localhost"));
        }
        // The room is opened before sync tells anything of it.
        let (events, next) = server.tells_before(4, 3);
        cache.inner.conclude_backwards_pagination_from_network(events, None, next).await.unwrap();
        assert_eq!(ids(&cache).await, ["2", "3", "4"]);

        let event = server.takes(user_id!("@other:localhost"));
        hears(&cache, Timeline { limited: false, prev_batch: None, events: vec![event] }).await;
        assert_eq!(ids(&cache).await, ["2", "3", "4", "5"]);
    }

    /// Somebody has read on for a while since. The server says then that sync begins only now, and
    /// has nothing to tell of what was before that.
    #[async_test]
    async fn test_a_way_back_that_comes_late_takes_nothing_away() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = ruma::room_id!("!room:localhost");
        client.base_client().get_or_create_room(room_id, RoomState::Joined);
        let (cache, _drop_handles) = client.event_cache().unwrap().room(room_id).await.unwrap();

        let mut server = Server { room_id, seed: 1, events: Vec::new(), blocks: false };
        for _ in 0..4 {
            server.takes(user_id!("@other:localhost"));
        }
        let (events, next) = server.tells_before(4, 3);
        cache.inner.conclude_backwards_pagination_from_network(events, None, next).await.unwrap();
        {
            let mut state = cache.inner.state.write().await.unwrap();
            let (_, since) = state.state.began_with_an_answer_up_to.as_mut().unwrap();
            *since = ruma::time::Instant::now().checked_sub(super::super::state::BEGINS).unwrap();
        }

        let event = server.takes(user_id!("@other:localhost"));
        let late = Timeline { limited: false, prev_batch: Some("4".to_owned()), events: vec![event] };
        hears(&cache, late).await;
        // Behind the gap, until somebody goes back that far.
        let LoadMoreEventsBackwardsOutcome::Gap { prev_token, .. } =
            cache.inner.load_more_events_backwards().await.unwrap()
        else {
            panic!("there's no gap")
        };
        cache
            .inner
            .conclude_backwards_pagination_from_network(Vec::new(), prev_token, None)
            .await
            .unwrap();
        while ids(&cache).await.len() < 4 {
            let outcome = cache.inner.load_more_events_backwards().await.unwrap();
            assert!(!matches!(outcome, LoadMoreEventsBackwardsOutcome::StartOfTimeline), "it's gone");
        }
        assert_eq!(ids(&cache).await, ["2", "3", "4", "5"]);
    }
}
