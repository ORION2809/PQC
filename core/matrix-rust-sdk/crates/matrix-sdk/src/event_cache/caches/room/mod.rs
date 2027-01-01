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

pub mod pagination;
mod state;
mod updates;

use std::{collections::BTreeMap, fmt, sync::Arc};

use eyeball::SharedObservable;
use matrix_sdk_base::{
    deserialized_responses::{AmbiguityChange, ThreadSummary},
    event_cache::Event,
    sync::Timeline,
};
use ruma::{
    EventId, OwnedEventId, OwnedMxcUri, OwnedRoomId, OwnedUserId, RoomId,
    events::{AnyRoomAccountDataEvent, relation::RelationType},
    serde::Raw,
};
use tokio::sync::{Notify, mpsc};
use tracing::{instrument, trace, warn};

use self::pagination::RoomPagination;
pub use self::{
    state::RoomEventCacheState,
    updates::{
        LinkedChunkUpdateSender, RoomEventCacheGenericUpdate, RoomEventCacheLinkedChunkUpdate,
        RoomEventCacheUpdate, RoomEventCacheUpdateSender,
    },
};
use super::{
    super::{
        EventsOrigin, Result,
        states::{CacheStateLock, StateLockWriteGuard, selectors::RoomStateSelector},
    },
    TimelineVectorDiffs,
    event_linked_chunk::sort_positions_descending,
    pagination::SharedPaginationStatus,
    read_receipts::MaybeReceiptEventContent,
    subscriber::{AutoShrinkMessage, Subscriber},
};
use crate::room::WeakRoom;

/// Not part of the upstream SDK: a redaction that exists only here.
#[cfg(feature = "experimental-search")]
fn redaction_here(event_id: &EventId, sender: &ruma::UserId) -> Raw<serde_json::Value> {
    Raw::new(&serde_json::json!({
        "type": "m.room.redaction",
        "event_id": "$emptied",
        "sender": sender,
        "origin_server_ts": ruma::MilliSecondsSinceUnixEpoch::now(),
        "redacts": event_id,
        "content": { "redacts": event_id },
    }))
    .expect("valid JSON")
}

/// The outcome of [`RoomEventCache::rfind_map_event_until_gap_by`].
#[derive(Debug)]
pub(crate) enum RFindMapOutcome<O> {
    /// An event matched the predicate.
    Found(O),

    /// No event matched before a gap: there may be more events to fetch.
    ReachedGap,

    /// No event matched, all the way to the start of the room.
    ReachedStart,

    /// No event matched within the maximum number of stored chunks to read.
    ReachedLimit,
}

/// A subset of an event cache, for a room.
///
/// Cloning is shallow, and thus is cheap to do.
#[derive(Clone)]
pub struct RoomEventCache {
    inner: Arc<RoomEventCacheInner>,
}

impl fmt::Debug for RoomEventCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomEventCache").finish_non_exhaustive()
    }
}

impl RoomEventCache {
    /// Create a new [`RoomEventCache`] using the given room and store.
    pub(super) fn new(
        room_id: OwnedRoomId,
        weak_room: WeakRoom,
        own_user_id: OwnedUserId,
        state: CacheStateLock<RoomStateSelector>,
        shared_pagination_status: SharedObservable<SharedPaginationStatus>,
        auto_shrink_sender: mpsc::Sender<AutoShrinkMessage>,
        update_sender: RoomEventCacheUpdateSender,
    ) -> Self {
        Self {
            inner: Arc::new(RoomEventCacheInner {
                room_id,
                weak_room,
                own_user_id,
                state,
                update_sender,
                pagination_batch_token_notifier: Notify::new(),
                auto_shrink_sender,
                shared_pagination_status,
            }),
        }
    }

    /// Get the room ID for this [`RoomEventCache`].
    pub fn room_id(&self) -> &RoomId {
        &self.inner.room_id
    }

    /// Get the owner of this [`RoomEventCache`].
    pub(super) fn own_user_id(&self) -> &OwnedUserId {
        &self.inner.own_user_id
    }

    /// Get the weak room of this [`RoomEventCache`].
    pub(super) fn weak_room(&self) -> &WeakRoom {
        &self.inner.weak_room
    }

    /// Read all current events.
    ///
    /// Use [`RoomEventCache::subscribe`] to get all current events, plus a
    /// subscriber.
    pub async fn events(&self) -> Result<Vec<Event>> {
        let state = self.inner.state.read().await?;

        Ok(state.room_linked_chunk().events().map(|(_position, item)| item.clone()).collect())
    }

    /// Subscribe to this room updates, after getting the initial list of
    /// events.
    ///
    /// Use [`RoomEventCache::events`] to get all current events without the
    /// subscriber. Creating, and especially dropping, a [`Subscriber`] isn't
    /// free, as it triggers side-effects.
    pub async fn subscribe(&self) -> Result<(Vec<Event>, Subscriber<RoomEventCacheUpdate>)> {
        // Not part of the upstream SDK. The last subscriber can have gone only
        // just now, and the task that shrinks the room hasn't heard of it yet.
        {
            let mut state = self.inner.state.write().await?;
            state.shrink_if_long_without_subscribers().await?;
            // Something may have failed after it had changed the room, and told nobody yet. What
            // is given out below has it already, and would get it a second time.
            let diffs = state.room_linked_chunk_mut().updates_as_vector_diffs();
            if !diffs.is_empty() {
                state.update_sender.send(
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                        diffs,
                        origin: EventsOrigin::Cache,
                    }),
                    Some(RoomEventCacheGenericUpdate { room_id: self.inner.room_id.clone() }),
                );
            }
        }

        let state = self.inner.state.read().await?;
        let events =
            state.room_linked_chunk().events().map(|(_position, item)| item.clone()).collect();

        let subscribers_handle = state.subscribers_handle();

        let subscriber = Subscriber::new(
            self.inner.update_sender.new_room_receiver(),
            AutoShrinkMessage::Room { room_id: self.inner.room_id.clone() },
            self.inner.auto_shrink_sender.clone(),
            subscribers_handle,
        );

        trace!("added a room event cache subscriber; new count: {}", subscribers_handle.count());

        Ok((events, subscriber))
    }

    /// Return a [`RoomPagination`] type useful for running back-pagination
    /// queries in the current room.
    pub fn pagination(&self) -> RoomPagination {
        RoomPagination::new(self.inner.clone())
    }

    /// Try to find a single event in this room, starting from the most recent
    /// event.
    ///
    /// The `predicate` receives the current event as its single argument.
    ///
    /// **Warning**! It looks into the loaded events from the in-memory linked
    /// chunk **only**. It doesn't look inside the storage.
    pub async fn rfind_map_event_in_memory_by<O, P>(&self, predicate: P) -> Result<Option<O>>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        Ok(self.inner.state.read().await?.rfind_map_event_in_memory_by(predicate))
    }

    /// Try to find a single event in this room, starting from the most recent
    /// event, and carrying on in the storage until a gap or the start of the
    /// room.
    ///
    /// Contrary to [`Self::rfind_map_event_in_memory_by`], it also reads up to
    /// `max_stored_chunkds` stored chunks preceding the in-memory ones.
    pub(crate) async fn rfind_map_event_until_gap_by<O, P>(
        &self,
        max_stored_chunks: usize,
        predicate: P,
    ) -> Result<RFindMapOutcome<O>>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        self.inner
            .state
            .read()
            .await?
            .rfind_map_event_until_gap_by(max_stored_chunks, predicate)
            .await
    }

    /// Try to find an event by ID in this room.
    ///
    /// It starts by looking into loaded events before looking inside the
    /// storage.
    pub async fn find_event(&self, event_id: &EventId) -> Result<Option<Event>> {
        // Not part of the upstream SDK, which says that there's no such event when
        // the store can't be read. Whoever asks could take that for an answer.
        let found = self.inner.state.read().await?.find_event(event_id).await?;
        Ok(found.map(|(_loc, event)| event))
    }

    /// Try to find an event by ID in this room, along with its related events.
    ///
    /// You can filter which types of related events to retrieve using `filter`.
    /// `None` will retrieve related events of any type.
    ///
    /// The related events are sorted like this:
    ///
    /// - events saved out-of-band (with `RoomEventCache::save_events`) will be
    ///   located at the beginning of the array.
    /// - events present in the linked chunk (be it in memory or in the storage)
    ///   will be sorted according to their ordering in the linked chunk.
    pub async fn find_event_with_relations(
        &self,
        event_id: &EventId,
        filter: Option<Vec<RelationType>>,
    ) -> Result<Option<(Event, Vec<Event>)>> {
        // Search in all loaded or stored events.
        // An error is an error here too, see `find_event`.
        self.inner.state.read().await?.find_event_with_relations(event_id, filter).await
    }

    /// Not part of the upstream SDK: an event, and only its latest edits.
    #[cfg(feature = "experimental-search")]
    pub(crate) async fn find_event_with_latest_edits(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(Event, Vec<Event>)>> {
        self.inner.state.read().await?.find_event_with_latest_edits(event_id).await
    }

    /// Try to find the related events for an event by ID in this room.
    ///
    /// You can filter which types of related events to retrieve using `filter`.
    /// `None` will retrieve related events of any type.
    ///
    /// The related events are sorted like this:
    ///
    /// - events saved out-of-band (with `RoomEventCache::save_events`) will be
    ///   located at the beginning of the array.
    /// - events present in the linked chunk (be it in memory or in the storage)
    ///   will be sorted according to their ordering in the linked chunk.
    pub async fn find_event_relations(
        &self,
        event_id: &EventId,
        filter: Option<Vec<RelationType>>,
    ) -> Result<Vec<Event>> {
        // Search in all loaded or stored events.
        self.inner.state.read().await?.find_event_relations(event_id, filter.clone()).await
    }

    /// Return a reference to the state.
    pub(in super::super) fn state(&self) -> &CacheStateLock<RoomStateSelector> {
        &self.inner.state
    }

    /// Handle an update from a joined room.
    #[instrument(skip_all, fields(room_id = %self.room_id()))]
    pub(super) async fn handle_joined_room_update(
        &self,
        timeline: Timeline,
        read_receipts: MaybeReceiptEventContent,
        account_data: Vec<Raw<AnyRoomAccountDataEvent>>,
        ambiguity_changes: BTreeMap<OwnedEventId, AmbiguityChange>,
        avatar_changes: Option<BTreeMap<OwnedUserId, Option<OwnedMxcUri>>>,
    ) -> Result<()> {
        self.inner
            .handle_timeline(timeline, read_receipts, ambiguity_changes, avatar_changes)
            .await?;
        self.inner.handle_account_data(account_data);

        Ok(())
    }

    /// Handle an update from a left room.
    #[instrument(skip_all, fields(room_id = %self.room_id()))]
    pub(super) async fn handle_left_room_update(
        &self,
        timeline: Timeline,
        ambiguity_changes: BTreeMap<OwnedEventId, AmbiguityChange>,
    ) -> Result<()> {
        self.inner
            .handle_timeline(timeline, MaybeReceiptEventContent::none(), ambiguity_changes, None)
            .await?;

        Ok(())
    }

    pub(in super::super) fn update_thread_summary(
        &self,
        thread_id: &EventId,
        new_thread_summary: ThreadSummary,
    ) -> Result<()> {
        // Nothing to do here apart of sending an update. The `ThreadSummary` is
        // stored inside `ThreadInfo` already, this cache doesn't need
        // to hold it.
        self.inner.update_sender.send(
            RoomEventCacheUpdate::UpdateThreadSummary {
                thread_root: thread_id.to_owned(),
                thread_summary: new_thread_summary,
            },
            Some(RoomEventCacheGenericUpdate { room_id: self.inner.room_id.clone() }),
        );

        Ok(())
    }

    /// Get a reference to the [`RoomEventCacheUpdateSender`].
    pub(in super::super) fn update_sender(&self) -> &RoomEventCacheUpdateSender {
        &self.inner.update_sender
    }

    /// Handle a single event from the `SendQueue`.
    pub(crate) async fn insert_sent_event_from_send_queue(&self, event: Event) -> Result<()> {
        self.inner.insert_sent_event_from_send_queue(event).await
    }

    /// Not part of the upstream SDK. Handle a redaction that came earlier and
    /// was found to be right only now.
    #[cfg(feature = "post-quantum")]
    pub(crate) async fn insert_redaction(&self, redaction: Event) -> Result<()> {
        let mut state = self.inner.state.write().await?;
        state.state.only_looks_again = true;
        let timeline = Timeline { limited: false, prev_batch: None, events: vec![redaction] };

        let done = self
            .inner
            .handle_timeline_inner(
                state,
                timeline,
                MaybeReceiptEventContent::none(),
                BTreeMap::new(),
                None,
            )
            .await;
        if done.is_err() {
            // It may not have got that far, and what comes next is from the server.
            self.inner.state.write().await?.state.only_looks_again = false;
        }
        done
    }

    /// Not part of the upstream SDK: count what is unread once more, after our
    /// user has ignored someone, or doesn't ignore them any more.
    pub(in super::super) async fn count_unread_again(&self) -> Result<()> {
        let mut state = self.inner.state.write().await?;
        // Also those that aren't loaded at the moment.
        state.count_all_again();
        state.update_read_receipts(None).await
    }

    /// Not part of the upstream SDK: whether this event is in memory, and nothing
    /// is missing between it and the newest ones.
    pub(in super::super) async fn has_all_after(&self, event_id: &EventId) -> bool {
        let Ok(state) = self.inner.state.read().await else { return false };
        state
            .room_linked_chunk()
            .rchunks()
            .find_map(|chunk| match chunk.content() {
                matrix_sdk_base::linked_chunk::ChunkContent::Gap(_) => Some(false),
                matrix_sdk_base::linked_chunk::ChunkContent::Items(events) => {
                    events.iter().any(|event| event.event_id() == Some(event_id)).then_some(true)
                }
            })
            .unwrap_or(false)
    }

    /// Not part of the upstream SDK: empty our own copies of these events, as if
    /// they had been redacted by our user. Nobody else hears of it, and the
    /// server can't bring them back.
    #[cfg(feature = "experimental-search")]
    pub async fn empty_our_copies(&self, events: &[OwnedEventId]) -> Result<()> {
        let mut state = self.inner.state.write().await?;
        let sender = state.own_user_id.clone();
        let mut redactions = Vec::with_capacity(events.len());

        for event_id in events {
            let redaction = redaction_here(event_id, &sender);
            state.redact_our_copy(event_id, redaction.cast_ref_unchecked()).await?;
            redactions.push(Event::from_plaintext(redaction.cast_unchecked()));
        }

        // Nobody can read them any more, so they don't count as unread ones.
        state.update_read_receipts(None).await?;

        // The words go from the search index as well.
        if !redactions.is_empty() {
            state.linked_chunk_update_sender.will_store(&self.inner.room_id, None).await;
        }
        state
            .linked_chunk_update_sender
            .send_to_search_index(self.inner.room_id.clone(), redactions);

        // Also when nothing of it is loaded: the room's record holds the words of its
        // newest message, and is made again after this.
        let diffs = state.room_linked_chunk_mut().updates_as_vector_diffs();
        state.update_sender.send(
            RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                diffs,
                origin: EventsOrigin::Cache,
            }),
            Some(RoomEventCacheGenericUpdate { room_id: self.inner.room_id.clone() }),
        );

        Ok(())
    }

    /// Not part of the upstream SDK: a redaction that is stored here, and whose
    /// event is still whole. The app was closed in between, or the disk was full.
    pub async fn redact_as_stored(&self, redaction: &Event) -> Result<()> {
        let mut state = self.inner.state.write().await?;
        state.maybe_apply_new_redaction(redaction).await?;
        let diffs = state.room_linked_chunk_mut().updates_as_vector_diffs();
        state.update_sender.send(
            RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                diffs,
                origin: EventsOrigin::Cache,
            }),
            Some(RoomEventCacheGenericUpdate { room_id: self.inner.room_id.clone() }),
        );
        Ok(())
    }

    /// Return a nice debug string (a vector of lines) for the linked chunk of
    /// events for this room.
    pub async fn debug_string(&self) -> Vec<String> {
        match self.inner.state.read().await {
            Ok(read_guard) => read_guard.room_linked_chunk().debug_string(),
            Err(err) => {
                warn!(?err, "Failed to obtain the read guard for the `RoomEventCache`");

                vec![]
            }
        }
    }
}

/// The (non-cloneable) details of the `RoomEventCache`.
pub(super) struct RoomEventCacheInner {
    /// The room id for this room.
    room_id: OwnedRoomId,

    weak_room: WeakRoom,

    /// The user's own user id.
    own_user_id: OwnedUserId,

    /// State for this room's cache.
    state: CacheStateLock<RoomStateSelector>,

    /// A notifier that we received a new pagination token.
    pagination_batch_token_notifier: Notify,

    shared_pagination_status: SharedObservable<SharedPaginationStatus>,

    /// Sender to the auto-shrink channel.
    ///
    /// See doc comment around [`EventCache::auto_shrink_linked_chunk_task`] for
    /// more details.
    auto_shrink_sender: mpsc::Sender<AutoShrinkMessage>,

    /// Update sender for this room.
    update_sender: RoomEventCacheUpdateSender,
}

impl RoomEventCacheInner {
    fn handle_account_data(&self, account_data: Vec<Raw<AnyRoomAccountDataEvent>>) {
        if account_data.is_empty() {
            return;
        }

        let mut handled_read_marker = false;

        trace!("Handling account data");

        for raw_event in account_data {
            match raw_event.deserialize() {
                Ok(AnyRoomAccountDataEvent::FullyRead(ev)) => {
                    // If duplicated, do not forward read marker multiple times
                    // to avoid clutter the update channel.
                    if handled_read_marker {
                        continue;
                    }

                    handled_read_marker = true;

                    // Propagate to observers. (We ignore the error if there
                    // aren't any.)
                    self.update_sender.send(
                        RoomEventCacheUpdate::MoveReadMarkerTo { event_id: ev.content.event_id },
                        None,
                    );
                }

                Ok(_) => {
                    // We're not interested in other room account data updates,
                    // at this point.
                }

                Err(e) => {
                    let event_type = raw_event.get_field::<String>("type").ok().flatten();
                    warn!(event_type, "Failed to deserialize account data: {e}");
                }
            }
        }
    }

    /// Handle a [`Timeline`], i.e. new events received by a sync for this room.
    async fn handle_timeline(
        &self,
        timeline: Timeline,
        read_receipts: MaybeReceiptEventContent,
        ambiguity_changes: BTreeMap<OwnedEventId, AmbiguityChange>,
        avatar_changes: Option<BTreeMap<OwnedUserId, Option<OwnedMxcUri>>>,
    ) -> Result<()> {
        self.handle_timeline_inner(
            self.state.write().await?,
            timeline,
            read_receipts,
            ambiguity_changes,
            avatar_changes,
        )
        .await
    }

    /// Handle a single event from the `SendQueue`.
    ///
    /// The event is inserted if and only if the cache is not empty.
    async fn insert_sent_event_from_send_queue(&self, mut event: Event) -> Result<()> {
        event.waiting_on_remote_echo = true;

        let state = self.state.write().await?;

        // Insert the event if the room is not empty, otherwise it can break the
        // pagination logic when detecting the start of the timeline because no
        // gap can be inserted properly: it is impossible to compute a
        // `prev_batch` token here.
        if state.room_linked_chunk().events().next().is_some() {
            return self
                .handle_timeline_inner(
                    state,
                    Timeline { limited: false, prev_batch: None, events: vec![event] },
                    MaybeReceiptEventContent::none(),
                    BTreeMap::new(),
                    None,
                )
                .await;
        }

        Ok(())
    }

    async fn handle_timeline_inner(
        &self,
        mut state: StateLockWriteGuard<'_, RoomEventCacheState>,
        timeline: Timeline,
        read_receipts: MaybeReceiptEventContent,
        ambiguity_changes: BTreeMap<OwnedEventId, AmbiguityChange>,
        avatar_changes: Option<BTreeMap<OwnedUserId, Option<OwnedMxcUri>>>,
    ) -> Result<()> {
        if timeline.events.is_empty()
            && timeline.prev_batch.is_none()
            && read_receipts.is_none()
            && ambiguity_changes.is_empty()
            && avatar_changes.as_ref().is_none_or(|avatars| avatars.is_empty())
        {
            return Ok(());
        }

        trace!("adding new events");

        let (stored_prev_batch_token, timeline_event_diffs) =
            state.handle_sync(timeline, &read_receipts).await?;

        // Now that all events have been added, we can trigger the
        // `pagination_token_notifier`.
        if stored_prev_batch_token {
            self.pagination_batch_token_notifier.notify_one();
        }

        // The order matters here: first send the timeline event diffs, then
        // only the related events (members, etc.). Read receipts are broadcast
        // by `Caches::handle_joined_room_update`, after this.
        //
        // The diffs must be sent while the state lock is still held: the
        // indices they carry are only valid if no other change to the linked
        // chunk is sent before them.
        if !timeline_event_diffs.is_empty() {
            state.update_sender.send(
                RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                    diffs: timeline_event_diffs,
                    origin: EventsOrigin::Sync,
                }),
                Some(RoomEventCacheGenericUpdate { room_id: self.room_id.clone() }),
            );
        }

        if !ambiguity_changes.is_empty() || avatar_changes.as_ref().is_some_and(|c| !c.is_empty()) {
            self.update_sender.send(
                RoomEventCacheUpdate::UpdateMembers { ambiguity_changes, avatar_changes },
                None,
            );
        }

        state.shrink_if_long_without_subscribers().await
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk_base::{RoomState, event_cache::Event};
    use matrix_sdk_test::{TestRoom, User, async_test, event_factory::EventFactory};
    use ruma::{
        event_id,
        events::{relation::RelationType, room::message::RoomMessageEventContentWithoutRelation},
    };

    use crate::test_utils::client::MockClientBuilder;

    #[async_test]
    async fn test_find_event_by_id_with_edit_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        assert_relations(
            room_id,
            f.text_msg("Original event").event_id(original_id).into(),
            f.text_msg("* An edited event")
                .edit(
                    original_id,
                    RoomMessageEventContentWithoutRelation::text_plain("And edited event"),
                )
                .event_id(related_id)
                .into(),
            f,
        )
        .await;
    }

    #[async_test]
    async fn test_find_event_by_id_with_thread_reply_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        assert_relations(
            room_id,
            f.text_msg("Original event").event_id(original_id).into(),
            f.text_msg("A reply").in_thread(original_id, related_id).event_id(related_id).into(),
            f,
        )
        .await;
    }

    #[async_test]
    async fn test_find_event_by_id_with_reaction_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        assert_relations(
            room_id,
            f.text_msg("Original event").event_id(original_id).into(),
            f.reaction(original_id, ":D").event_id(related_id).into(),
            f,
        )
        .await;
    }

    #[async_test]
    async fn test_find_event_by_id_with_poll_response_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        assert_relations(
            room_id,
            f.poll_start("Poll start event", "A poll question", vec!["An answer"])
                .event_id(original_id)
                .into(),
            f.poll_response(vec!["1"], original_id).event_id(related_id).into(),
            f,
        )
        .await;
    }

    #[async_test]
    async fn test_find_event_by_id_with_poll_end_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        assert_relations(
            room_id,
            f.poll_start("Poll start event", "A poll question", vec!["An answer"])
                .event_id(original_id)
                .into(),
            f.poll_end("Poll ended", original_id).event_id(related_id).into(),
            f,
        )
        .await;
    }

    #[async_test]
    async fn test_find_event_by_id_with_filtered_relationships() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let associated_related_id = event_id!("$recursive_related");
        let room_id = TestRoom::Default;
        let event_factory = EventFactory::new().room(room_id).sender(User::Default);

        let original_event = event_factory.text_msg("Original event").event_id(original_id).into();
        let related_event = event_factory
            .text_msg("* Edited event")
            .edit(original_id, RoomMessageEventContentWithoutRelation::text_plain("Edited event"))
            .event_id(related_id)
            .into();
        let associated_related_event =
            event_factory.reaction(related_id, "🤡").event_id(associated_related_id).into();

        let client = MockClientBuilder::new(None).build().await;

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        {
            let mut state = room_event_cache.inner.state.write().await.unwrap();

            // Save the original event.
            state.save_events([original_event]).await.unwrap();

            // Save the related event.
            state.save_events([related_event]).await.unwrap();

            // Save the associated related event, which redacts the related
            // event.
            state.save_events([associated_related_event]).await.unwrap();
        }

        let filter = Some(vec![RelationType::Replacement]);
        let (event, related_events) = room_event_cache
            .find_event_with_relations(original_id, filter)
            .await
            .expect("Failed to find the event with relations")
            .expect("Event has no relation");
        // Fetched event is the right one.
        let cached_event_id = event.event_id().unwrap();
        assert_eq!(cached_event_id, original_id);

        // There's only the edit event (an edit event can't have its own edit
        // event).
        assert_eq!(related_events.len(), 1);

        let related_event_id = related_events[0].event_id().unwrap();
        assert_eq!(related_event_id, related_id);

        // Now we'll filter threads instead, there should be no related events
        let filter = Some(vec![RelationType::Thread]);
        let (event, related_events) = room_event_cache
            .find_event_with_relations(original_id, filter)
            .await
            .expect("Failed to find the event with relations")
            .expect("Event has no relation");

        // Fetched event is the right one.
        let cached_event_id = event.event_id().unwrap();
        assert_eq!(cached_event_id, original_id);
        // No Thread related events found
        assert!(related_events.is_empty());
    }

    #[async_test]
    async fn test_find_event_by_id_with_recursive_relation() {
        let original_id = event_id!("$original");
        let related_id = event_id!("$related");
        let associated_related_id = event_id!("$recursive_related");
        let room_id = TestRoom::Default;
        let event_factory = EventFactory::new().room(room_id).sender(User::Default);

        let original_event = event_factory.text_msg("Original event").event_id(original_id).into();
        let related_event = event_factory
            .text_msg("* Edited event")
            .edit(original_id, RoomMessageEventContentWithoutRelation::text_plain("Edited event"))
            .event_id(related_id)
            .into();
        let associated_related_event =
            event_factory.reaction(related_id, "👍").event_id(associated_related_id).into();

        let client = MockClientBuilder::new(None).build().await;

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        {
            let mut state = room_event_cache.inner.state.write().await.unwrap();

            // Save the original event.
            state.save_events([original_event]).await.unwrap();

            // Save the related event.
            state.save_events([related_event]).await.unwrap();

            // Save the associated related event, which redacts the related
            // event.
            state.save_events([associated_related_event]).await.unwrap();
        }

        let (event, related_events) = room_event_cache
            .find_event_with_relations(original_id, None)
            .await
            .expect("Failed to find the event with relations")
            .expect("Event has no relation");
        // Fetched event is the right one.
        let cached_event_id = event.event_id().unwrap();
        assert_eq!(cached_event_id, original_id);

        // There are both the related id and the associatively related id
        assert_eq!(related_events.len(), 2);

        let related_event_id = related_events[0].event_id().unwrap();
        assert_eq!(related_event_id, related_id);
        let related_event_id = related_events[1].event_id().unwrap();
        assert_eq!(related_event_id, associated_related_id);
    }

    async fn assert_relations(
        room_id: TestRoom,
        original_event: Event,
        related_event: Event,
        event_factory: EventFactory,
    ) {
        let client = MockClientBuilder::new(None).build().await;

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        let original_event_id = original_event.event_id().unwrap().to_owned();
        let related_id = related_event.event_id().unwrap().to_owned();

        {
            let mut state = room_event_cache.inner.state.write().await.unwrap();

            // Save the original event.
            state.save_events([original_event]).await.unwrap();

            // Save an unrelated event to check it's not in the related events
            // list.
            let unrelated_id = event_id!("$2");
            state
                .save_events([event_factory
                    .text_msg("An unrelated event")
                    .event_id(unrelated_id)
                    .into()])
                .await
                .unwrap();

            // Save the related event.
            state.save_events([related_event]).await.unwrap();
        }

        let (event, related_events) = room_event_cache
            .find_event_with_relations(&original_event_id, None)
            .await
            .expect("Failed to find the event with relations")
            .expect("Event has no relation");
        // Fetched event is the right one.
        let cached_event_id = event.event_id().unwrap();
        assert_eq!(cached_event_id, original_event_id);

        // There is only the actually related event in the related ones
        let related_event_id = related_events[0].event_id().unwrap();
        assert_eq!(related_event_id, related_id);
    }
}

#[cfg(all(test, not(target_family = "wasm")))] // This uses the cross-process lock, so needs time support.
mod timed_tests {
    use std::{ops::Not, sync::Arc};

    use assert_matches::assert_matches;
    use eyeball_im::VectorDiff;
    use futures_util::FutureExt;
    use matrix_sdk_base::{
        RoomState,
        event_cache::{
            Event, Gap,
            store::{ControlledMemoryStore, EventCacheStore as _, MemoryStore},
        },
        linked_chunk::{
            ChunkContent, ChunkIdentifier, LinkedChunkId, Position, Update,
            lazy_loader::from_all_chunks,
        },
        store::StoreConfig,
        sync::Timeline,
    };
    use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
    use matrix_sdk_test::{TestRoom, User, async_test, event_factory::EventFactory};
    use ruma::{
        EventId, event_id,
        events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent},
        serde::Raw,
    };
    use serde_json::json;
    use strass::assert_let;
    use tokio::task::yield_now;

    use super::{
        super::{
            super::{TimelineVectorDiffs, states::ReloadPreprocessing},
            pagination::LoadMoreEventsBackwardsOutcome,
        },
        MaybeReceiptEventContent, RoomEventCache, RoomEventCacheGenericUpdate,
        RoomEventCacheUpdate,
    };
    use crate::{assert_let_timeout, test_utils::client::MockClientBuilder};

    #[async_test]
    async fn test_write_to_storage() {
        let room_id = TestRoom::Default;
        let event_id_0 = event_id!("$ev0");
        let f = EventFactory::new().room(room_id).sender(User::Default);

        let event_cache_store = Arc::new(MemoryStore::new());

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Propagate an update for a message and a prev-batch token.
        let timeline = Timeline {
            limited: true,
            prev_batch: Some("raclette".to_owned()),
            events: vec![f.text_msg("hey yo").event_id(event_id_0).into_event()],
        };

        room_event_cache
            .handle_joined_room_update(
                timeline,
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // Just checking the generic update is correct.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(expected_room_id, room_id);
            }
        );
        assert!(generic_stream.is_empty());

        // Check the storage.
        let linked_chunk = from_all_chunks::<3, _, _>(
            event_cache_store.load_all_chunks(LinkedChunkId::Room(room_id.into())).await.unwrap(),
        )
        .unwrap()
        .unwrap();

        assert_eq!(linked_chunk.chunks().count(), 2);

        let mut chunks = linked_chunk.chunks();

        // We start with the gap.
        assert_matches!(chunks.next().unwrap().content(), ChunkContent::Gap(gap) => {
            assert_eq!(gap.token, "raclette");
        });

        // Then we have the stored event.
        assert_matches!(chunks.next().unwrap().content(), ChunkContent::Items(events) => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_id(), Some(event_id_0));
        });

        // That's all, folks!
        assert!(chunks.next().is_none());
    }

    #[async_test]
    async fn test_write_to_storage_strips_bundled_relations() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        let event_cache_store = Arc::new(MemoryStore::new());

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Propagate an update for a message with bundled relations.
        let ev = f
            .text_msg("hey yo")
            .sender(User::Alice)
            .with_bundled_edit(f.text_msg("Hello, Kind Sir").sender(User::Alice))
            .into_event();

        let timeline = Timeline { limited: false, prev_batch: None, events: vec![ev] };

        room_event_cache
            .handle_joined_room_update(
                timeline,
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // Just checking the generic update is correct.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(expected_room_id, room_id);
            }
        );
        assert!(generic_stream.is_empty());

        // The in-memory linked chunk keeps the bundled relation.
        {
            let events = room_event_cache.events().await.unwrap();

            assert_eq!(events.len(), 1);

            let ev = events[0].raw().deserialize().unwrap();
            assert_let!(
                AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(msg)) = ev
            );

            let original = msg.as_original().unwrap();
            assert_eq!(original.content.body(), "hey yo");
            assert!(original.unsigned.relations.replace.is_some());
        }

        // The one in storage does not.
        let linked_chunk = from_all_chunks::<3, _, _>(
            event_cache_store.load_all_chunks(LinkedChunkId::Room(room_id.into())).await.unwrap(),
        )
        .unwrap()
        .unwrap();

        assert_eq!(linked_chunk.chunks().count(), 1);

        let mut chunks = linked_chunk.chunks();
        assert_matches!(chunks.next().unwrap().content(), ChunkContent::Items(events) => {
            assert_eq!(events.len(), 1);

            let ev = events[0].raw().deserialize().unwrap();
            assert_let!(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(msg)) = ev);

            let original = msg.as_original().unwrap();
            assert_eq!(original.content.body(), "hey yo");
            assert!(original.unsigned.relations.replace.is_none());
        });

        // That's all, folks!
        assert!(chunks.next().is_none());
    }

    #[async_test]
    async fn test_clear() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        let event_id1 = event_id!("$1");
        let event_id2 = event_id!("$2");

        let ev1 = f.text_msg("hello world").event_id(event_id1).into_event();
        let ev2 = f.text_msg("how's it going").event_id(event_id2).into_event();

        // Prefill the store with some data.
        let event_cache_store = Arc::new(MemoryStore::new());
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    // An empty items chunk.
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    // A gap chunk.
                    Update::NewGapChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        // Chunk IDs aren't supposed to be ordered, so use a
                        // random value here.
                        new: ChunkIdentifier::new(42),
                        next: None,
                        gap: Gap { token: "comté".to_owned() },
                    },
                    // Another items chunk, non-empty this time.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(42)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev1.clone()],
                    },
                    // And another items chunk, non-empty again.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(1)),
                        new: ChunkIdentifier::new(2),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(2), 0),
                        items: vec![ev2.clone()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let (items, mut stream) = room_event_cache.subscribe().await.unwrap();
        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        // The room knows about all cached events.
        {
            assert!(room_event_cache.find_event(event_id1).await.unwrap().is_some());
            assert!(room_event_cache.find_event(event_id2).await.unwrap().is_some());
        }

        // But only part of events are loaded from the store
        {
            // The room must contain only one event because only one chunk has
            // been loaded.
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].event_id().unwrap(), event_id2);

            assert!(stream.is_empty());
        }

        // Let's load more chunks to load all events.
        {
            room_event_cache.pagination().run_backwards_once(20).await.unwrap();

            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                    stream.recv()
            );
            assert_eq!(diffs.len(), 1);
            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                // Here you are `event_id1`!
                assert_eq!(event.event_id().unwrap(), event_id1);
            });

            assert!(stream.is_empty());

            assert_let_timeout!(
                Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) =
                    generic_stream.recv()
            );
            assert_eq!(room_id, expected_room_id);
            assert!(generic_stream.is_empty());
        }

        // After clearing,…
        event_cache.clear_all_rooms().await.unwrap();

        //… we get an update that the content has been cleared.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_let!(VectorDiff::Clear = &diffs[0]);

        // … same with a generic update.
        assert_let_timeout!(
            Ok(RoomEventCacheGenericUpdate { room_id: received_room_id }) = generic_stream.recv()
        );
        assert_eq!(received_room_id, room_id);
        assert!(generic_stream.is_empty());

        // Events are forgotten by the event cache, after clearing a room.
        assert!(room_event_cache.find_event(event_id1).await.unwrap().is_none());

        // And their presence in a linked chunk is forgotten.
        let items = room_event_cache.events().await.unwrap();
        assert!(items.is_empty());

        // The event cache store is fully empty.
        assert!(
            event_cache_store
                .load_all_chunks(LinkedChunkId::Room(room_id.into()))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[async_test]
    async fn test_load_from_storage() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        let event_id1 = event_id!("$1");
        let event_id2 = event_id!("$2");

        let ev1 = f.text_msg("hello world").sender(User::Alice).event_id(event_id1).into_event();
        let ev2 = f.text_msg("how's it going").sender(User::Bob).event_id(event_id2).into_event();

        // Prefill the store with some data.
        let event_cache_store = Arc::new(MemoryStore::new());
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    // An empty items chunk.
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    // A gap chunk.
                    Update::NewGapChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        // Chunk IDs aren't supposed to be ordered, so use a
                        // random value here.
                        new: ChunkIdentifier::new(42),
                        next: None,
                        gap: Gap { token: "cheddar".to_owned() },
                    },
                    // Another items chunk, non-empty this time.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(42)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev1.clone()],
                    },
                    // And another items chunk, non-empty again.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(1)),
                        new: ChunkIdentifier::new(2),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(2), 0),
                        items: vec![ev2.clone()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        // Let's check whether the generic updates are received for the
        // initialisation.
        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // The room event cache has been loaded. A generic update must have been
        // triggered.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(room_id, expected_room_id);
            }
        );
        assert!(generic_stream.is_empty());

        let (items, mut stream) = room_event_cache.subscribe().await.unwrap();

        // The initial items contain one event because only the last chunk is
        // loaded by default.
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].event_id().unwrap(), event_id2);
        assert!(stream.is_empty());

        // The event cache knows only all events though, even if they aren't
        // loaded.
        assert!(room_event_cache.find_event(event_id1).await.unwrap().is_some());
        assert!(room_event_cache.find_event(event_id2).await.unwrap().is_some());

        // Let's paginate to load more events.
        room_event_cache.pagination().run_backwards_once(20).await.unwrap();

        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
            assert_eq!(event.event_id().unwrap(), event_id1);
        });

        assert!(stream.is_empty());

        // A generic update is triggered too.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(expected_room_id, room_id);
            }
        );
        assert!(generic_stream.is_empty());

        // A new update with one of these events leads to deduplication.
        let timeline = Timeline { limited: false, prev_batch: None, events: vec![ev2] };

        room_event_cache
            .handle_joined_room_update(
                timeline,
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // Just checking the generic update is correct. There is a duplicate
        // event, so no generic changes whatsoever!
        assert!(generic_stream.recv().now_or_never().is_none());

        // The stream doesn't report these changes _yet_. Use the items vector
        // given when subscribing, to check that the items correspond to their
        // new positions. The duplicated item is removed (so it's not the first
        // element anymore), and it's added to the back of the list.
        let items = room_event_cache.events().await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].event_id().unwrap(), event_id1);
        assert_eq!(items[1].event_id().unwrap(), event_id2);
    }

    /// Back-paginating goes past an empty chunk reloaded from the store, and
    /// keeps paginating afterwards.
    #[async_test]
    async fn test_paginate_past_empty_stored_chunk() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Default);

        // Prefill the store with an items chunk, an empty items chunk, and
        // another items chunk.
        let event_cache_store = Arc::new(MemoryStore::new());
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![f.text_msg("hello").event_id(event_id!("$0")).into_event()],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(1)),
                        new: ChunkIdentifier::new(2),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(2), 0),
                        items: vec![f.text_msg("world").event_id(event_id!("$1")).into_event()],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();
        let pagination = room_event_cache.pagination();

        // The pagination goes past the empty chunk, and loads the event before
        // it.
        let outcome = pagination.run_backwards_once(20).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(outcome.events[0].event_id().unwrap(), event_id!("$0"));
        assert!(outcome.reached_start);

        // Paginating again still works, and there's nothing left to load.
        let outcome = pagination.run_backwards_once(20).await.unwrap();
        assert!(outcome.events.is_empty());
        assert!(outcome.reached_start);

        let events = room_event_cache.events().await.unwrap();
        assert_eq!(events.len(), 2);
    }

    #[async_test]
    async fn test_load_from_storage_resilient_to_failure() {
        let room_id = TestRoom::Default;

        let event = EventFactory::new()
            .room(room_id)
            .sender(User::Default)
            .text_msg("foo")
            .event_id(event_id!("$42"))
            .into_event();

        // Prefill the store with invalid data: two chunks that form a cycle.
        let event_cache_store = Arc::new(MemoryStore::new());
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: Some(ChunkIdentifier::new(0)),
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("holder"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let event_cache = client.event_cache().unwrap();

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let items = room_event_cache.events().await.unwrap();

        // Not as upstream, where all is gone then: only the order was invalid, and
        // it's made again.
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].event_id(), Some(event_id!("$42")));

        let raw_chunks =
            event_cache_store.load_all_chunks(LinkedChunkId::Room(room_id.into())).await.unwrap();
        assert_eq!(raw_chunks.len(), 1);
    }

    async fn sync_events(room_event_cache: &RoomEventCache, events: Vec<Event>) {
        room_event_cache
            .handle_joined_room_update(
                Timeline { limited: false, prev_batch: None, events },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();
    }

    async fn event_ids(room_event_cache: &RoomEventCache) -> Vec<String> {
        let events = room_event_cache.events().await.unwrap();
        events.iter().map(|event| event.event_id().unwrap().to_string()).collect()
    }

    #[async_test]
    async fn test_sync_of_sent_events_keeps_them_in_place() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev_x = f.text_msg("x").sender(User::Alice).event_id(event_id!("$x")).into_event();
        let ev_a = f.text_msg("a").sender(&own_user_id).event_id(event_id!("$a")).into_event();
        let ev_b = f.text_msg("b").sender(&own_user_id).event_id(event_id!("$b")).into_event();

        sync_events(&room_event_cache, vec![ev_x]).await;

        // The send queue eagerly inserts our sent events.
        room_event_cache.insert_sent_event_from_send_queue(ev_a.clone()).await.unwrap();
        room_event_cache.insert_sent_event_from_send_queue(ev_b).await.unwrap();

        let (_, mut stream) = room_event_cache.subscribe().await.unwrap();

        // Sync lags behind, and only returns `$a`: it's replaced in place.
        sync_events(&room_event_cache, vec![ev_a]).await;

        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_let!(VectorDiff::Set { index: 1, .. } = &diffs[0]);

        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$a", "$b"]);
    }

    #[async_test]
    async fn test_sync_inserts_new_events_before_unsynced_sent_events() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let theirs = |id: &str| {
            f.text_msg(id).sender(User::Alice).event_id(EventId::parse(id).unwrap()).into_event()
        };
        let ours = |id: &str| {
            f.text_msg(id).sender(&own_user_id).event_id(EventId::parse(id).unwrap()).into_event()
        };

        sync_events(&room_event_cache, vec![theirs("$x")]).await;

        // The send queue eagerly inserts our sent events.
        room_event_cache.insert_sent_event_from_send_queue(ours("$a")).await.unwrap();

        // A new event sent right before `$a` goes before it.
        sync_events(&room_event_cache, vec![theirs("$m"), ours("$a")]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$m", "$a"]);

        for id in ["$b", "$d"] {
            room_event_cache.insert_sent_event_from_send_queue(ours(id)).await.unwrap();
        }

        // New events sent right before and after `$b` go before it and before
        // `$d`, not synced yet.
        sync_events(&room_event_cache, vec![theirs("$l"), ours("$b"), theirs("$c")]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$m", "$a", "$l", "$b", "$c", "$d"]);

        // `$d` is synced along with an event we already had, and new events go
        // to the back again.
        sync_events(&room_event_cache, vec![theirs("$c"), ours("$d")]).await;
        sync_events(&room_event_cache, vec![theirs("$o")]).await;
        assert_eq!(
            event_ids(&room_event_cache).await,
            ["$x", "$m", "$a", "$l", "$b", "$c", "$d", "$o"]
        );
    }

    /// Not part of the upstream SDK.
    #[async_test]
    async fn test_a_sent_event_that_sync_skipped_moves_nothing() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev = |id: &str, user: &ruma::UserId| {
            f.text_msg(id).sender(user).event_id(EventId::parse(id).unwrap()).into_event()
        };
        let alice = ruma::user_id!("@alice:localhost");

        sync_events(&room_event_cache, vec![ev("$x", alice)]).await;

        // `$a` fell into a gap, and the answer to it came late. Sync won't return it.
        for id in ["$a", "$b"] {
            let sent = ev(id, &own_user_id);
            room_event_cache.insert_sent_event_from_send_queue(sent).await.unwrap();
        }
        sync_events(&room_event_cache, vec![ev("$b", &own_user_id), ev("$c", alice)]).await;

        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$a", "$b", "$c"]);
    }

    #[async_test]
    async fn test_gappy_sync_ignores_unsynced_sent_events_before_the_gap() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev_x = f.text_msg("x").sender(User::Alice).event_id(event_id!("$x")).into_event();
        let ev_a = f.text_msg("a").sender(&own_user_id).event_id(event_id!("$a")).into_event();
        let ev_y = f.text_msg("y").sender(User::Alice).event_id(event_id!("$y")).into_event();
        let ev_w = f.text_msg("w").sender(User::Alice).event_id(event_id!("$w")).into_event();
        let ev_b = f.text_msg("b").sender(&own_user_id).event_id(event_id!("$b")).into_event();
        let ev_v = f.text_msg("v").sender(User::Alice).event_id(event_id!("$v")).into_event();
        let ev_u = f.text_msg("u").sender(User::Alice).event_id(event_id!("$u")).into_event();

        sync_events(&room_event_cache, vec![ev_x]).await;
        room_event_cache.insert_sent_event_from_send_queue(ev_a).await.unwrap();

        // A gappy sync never returns `$a`.
        room_event_cache
            .handle_joined_room_update(
                Timeline { limited: true, prev_batch: Some("gap".to_owned()), events: vec![ev_y] },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // `$a` is before the gap: new events don't go before it anymore.
        sync_events(&room_event_cache, vec![ev_w]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$w"]);

        // The gappy sync skipped `$b` too, but its send response arrives after
        // it: sync never returns it either.
        room_event_cache.insert_sent_event_from_send_queue(ev_b).await.unwrap();

        // A sync built before the send response may miss `$b`, but the next one
        // would have returned it: new events go to the back again.
        sync_events(&room_event_cache, vec![ev_v]).await;
        sync_events(&room_event_cache, vec![ev_u]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$w", "$v", "$b", "$u"]);
    }

    /// Not part of the upstream SDK: an answer changed the room, and then the
    /// disk was full, before anybody was told. Whoever opens the chat then has it
    /// once, and so has whoever had it open.
    #[async_test]
    async fn test_what_was_told_to_nobody_isnt_told_twice() {
        use ruma::user_id;

        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id).sender(user_id!("@alice:localhost"));
        let ev = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap()).into_event();
        sync_events(&cache, vec![ev("$1")]).await;
        let (events, mut news) = cache.subscribe().await.unwrap();
        let mut first = events.into_iter().collect::<eyeball_im::Vector<_>>();

        cache
            .inner
            .state
            .write()
            .await
            .unwrap()
            .room_linked_chunk_mut()
            .push_live_events(None, &[ev("$2")]);

        let (events, mut later) = cache.subscribe().await.unwrap();
        let mut second = events.into_iter().collect::<eyeball_im::Vector<_>>();
        sync_events(&cache, vec![ev("$3")]).await;

        for (news, has) in [(&mut news, &mut first), (&mut later, &mut second)] {
            while let Ok(update) = news.try_recv() {
                if let RoomEventCacheUpdate::UpdateTimelineEvents(told) = update {
                    told.diffs.into_iter().for_each(|diff| diff.apply(has));
                }
            }
            let has = has.iter().map(|event| event.event_id().unwrap().as_str());
            assert_eq!(has.collect::<Vec<_>>(), ["$1", "$2", "$3"]);
        }
    }

    /// Not part of the upstream SDK: on a slow line our own event can be here
    /// before one that the server had first. A redaction that was looked at once
    /// more isn't an answer of the server, and says nothing about ours.
    #[cfg(feature = "post-quantum")]
    #[async_test]
    async fn test_an_own_event_that_was_here_first_goes_where_the_server_has_it() {
        use ruma::{MilliSecondsSinceUnixEpoch, UInt, user_id};

        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev = |id: &str, user: &ruma::UserId, at: u64| {
            let event = f.text_msg(id).sender(user).event_id(&EventId::parse(id).unwrap());
            event.server_ts(MilliSecondsSinceUnixEpoch(UInt::new_saturating(at))).into_event()
        };
        let (alice, bob, carol) =
            (user_id!("@alice:localhost"), user_id!("@bob:localhost"), user_id!("@carol:localhost"));

        for reloads in [false, true] {
            let n = if reloads { 10_000 } else { 0 };
            let id = |name: &str| format!("${name}{n}");
            sync_events(&cache, vec![ev(&id("x"), alice, n + 1_000)]).await;
            // Its answer took a second, and Bob's was with the server before.
            let sent = ev(&id("a"), &own_user_id, n + 4_000);
            cache.insert_sent_event_from_send_queue(sent).await.unwrap();
            if reloads {
                // What is stored doesn't say that it waits for its echo.
                let mut state = cache.inner.state.write().await.unwrap();
                let place = state.room_linked_chunk().revents().next().unwrap().0;
                let mut event = state.room_linked_chunk().revents().next().unwrap().1.clone();
                event.waiting_on_remote_echo = false;
                state.room_linked_chunk_mut().replace_event_at(place, event).unwrap();
            } else {
                let redaction = f
                    .redaction(event_id!("$long-gone"))
                    .sender(alice)
                    .event_id(event_id!("$redaction"))
                    .into_event();
                cache.insert_redaction(redaction).await.unwrap();
            }
            sync_events(&cache, vec![ev(&id("b"), bob, n + 2_000)]).await;
            let news = vec![ev(&id("a"), &own_user_id, n + 3_000), ev(&id("d"), carol, n + 5_000)];
            sync_events(&cache, news).await;

            let has = event_ids(&cache).await;
            let has = has.iter().filter(|one| *one != "$redaction").collect::<Vec<_>>();
            assert_eq!(has[has.len() - 4..], [&id("x"), &id("b"), &id("a"), &id("d")]);
        }
    }

    /// Not part of the upstream SDK: a homeserver leaves out what people wrote
    /// whom the user has blocked. Between the user's own events it stays between
    /// these.
    #[async_test]
    async fn test_what_was_left_out_stays_between_our_own_events() {
        use ruma::{MilliSecondsSinceUnixEpoch, UInt};

        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let me = |id: &EventId, at: u64| {
            let event = f.text_msg("me").sender(&own_user_id).event_id(id);
            event.server_ts(MilliSecondsSinceUnixEpoch(UInt::new_saturating(at))).into_event()
        };
        let other = f.text_msg("other").sender(User::Alice).event_id(event_id!("$2"));
        let other =
            other.server_ts(MilliSecondsSinceUnixEpoch(UInt::new_saturating(2_000))).into_event();
        let (one, three) = (me(event_id!("$1"), 1_000), me(event_id!("$3"), 3_000));
        let (four, five) = (me(event_id!("$4"), 4_000), me(event_id!("$5"), 5_000));

        sync_events(&room_event_cache, vec![one.clone(), other, three.clone(), four.clone()]).await;
        sync_events(&room_event_cache, vec![one, three, four, five]).await;

        assert_eq!(event_ids(&room_event_cache).await, ["$1", "$2", "$3", "$4", "$5"]);
    }

    /// Not part of the upstream SDK.
    #[async_test]
    async fn test_a_known_event_in_the_wrong_place_is_moved() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev_x = f.text_msg("x").sender(User::Alice).event_id(event_id!("$x")).into_event();
        let ev_y = f.text_msg("y").sender(User::Alice).event_id(event_id!("$y")).into_event();
        let ev_a = f.text_msg("a").sender(&own_user_id).event_id(event_id!("$a")).into_event();

        sync_events(&room_event_cache, vec![ev_x]).await;

        // `$a` is sent after `$y`, while a gappy sync that ends with `$y` is on its way.
        room_event_cache.insert_sent_event_from_send_queue(ev_a.clone()).await.unwrap();
        room_event_cache
            .handle_joined_room_update(
                Timeline {
                    limited: true,
                    prev_batch: Some("gap".to_owned()),
                    events: vec![ev_y.clone()],
                },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();
        // It doesn't go from the screen, and it isn't before the gap.
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$a"]);

        // The connection starts over, and the server tells of the newest events once
        // more.
        sync_events(&room_event_cache, vec![ev_y.clone(), ev_a.clone()]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$a"]);

        // Once it's in place, it stays there.
        sync_events(&room_event_cache, vec![ev_y, ev_a]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$a"]);
    }

    /// Not part of the upstream SDK.
    #[async_test]
    async fn test_a_sent_event_from_a_gap_goes_into_the_gap() {
        use ruma::room_id;

        use crate::test_utils::mocks::{MatrixMockServer, RoomMessagesResponseTemplate};

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let own_user_id = client.user_id().unwrap().to_owned();
        let room_id = room_id!("!r:localhost");

        server.sync_joined_room(&client, room_id).await;
        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev_x = f.text_msg("x").sender(User::Alice).event_id(event_id!("$x")).into_event();
        let ev_y = f.text_msg("y").sender(User::Alice).event_id(event_id!("$y")).into_event();
        let ev_a = f.text_msg("a").sender(&own_user_id).event_id(event_id!("$a")).into_event();

        sync_events(&room_event_cache, vec![ev_x.clone()]).await;

        // `$a` reaches the server before `$y`. The next sync is gappy and only has
        // `$y`, and the answer to `$a` comes after that.
        room_event_cache
            .handle_joined_room_update(
                Timeline { limited: true, prev_batch: Some("gap".to_owned()), events: vec![ev_y] },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();
        room_event_cache.insert_sent_event_from_send_queue(ev_a.clone()).await.unwrap();
        assert_eq!(event_ids(&room_event_cache).await, ["$y", "$a"]);

        // Both events in the gap are known.
        server
            .mock_room_messages()
            .match_from("gap")
            .ok(RoomMessagesResponseTemplate::default().end_token("older").events(vec![
                ev_a.raw().clone().cast_unchecked(),
                ev_x.raw().clone().cast_unchecked(),
            ]))
            .mock_once()
            .mount()
            .await;
        room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$a", "$y"]);
    }

    /// Nine events, `$e1` to `$e9`, and a server that tells about them.
    async fn nine_events_on(
        server: &crate::test_utils::mocks::MatrixMockServer,
        room_id: &ruma::RoomId,
        answers: &[(&str, Option<&str>, std::ops::Range<usize>, u64)],
    ) -> Vec<Event> {
        use ruma::{EventId, MilliSecondsSinceUnixEpoch, uint};

        use crate::test_utils::mocks::RoomMessagesResponseTemplate;

        let f = EventFactory::new().room(room_id);
        let events = (1..=9_u32)
            .map(|n| {
                f.text_msg(n.to_string())
                    .sender(User::Alice)
                    .event_id(&EventId::parse(format!("$e{n}")).unwrap())
                    .server_ts(MilliSecondsSinceUnixEpoch(uint!(1000) + n.into()))
                    .into_event()
            })
            .collect::<Vec<_>>();

        for (from, end, some, times) in answers.iter().cloned() {
            let answer = events[some].iter().rev().map(|e| e.raw().clone().cast_unchecked());
            let mut template =
                RoomMessagesResponseTemplate::default().events(answer.collect::<Vec<_>>());
            if let Some(end) = end {
                template = template.end_token(end);
            }
            server.mock_room_messages().match_from(from).ok(template).expect(times).mount().await;
        }

        events
    }

    /// Not part of the upstream SDK.
    #[async_test]
    async fn test_gaps_that_a_later_answer_covers_are_not_asked_about() {
        use ruma::room_id;

        use crate::test_utils::mocks::MatrixMockServer;

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let room_id = room_id!("!r:localhost");

        server.sync_joined_room(&client, room_id).await;
        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id).await.unwrap();

        let events = nine_events_on(
            &server,
            room_id,
            &[
                ("before 9", Some("before 3"), 2..8, 1),
                ("before 8", Some("before 2"), 1..7, 0),
                ("before 7", Some("before 1"), 0..6, 0),
                ("before 3", None, 0..2, 1),
            ],
        )
        .await;

        // A busy room: each sync has only its newest event, and a gap before it.
        for n in [7, 8, 9] {
            room_event_cache
                .handle_joined_room_update(
                    Timeline {
                        limited: true,
                        prev_batch: Some(format!("before {n}")),
                        events: vec![events[n - 1].clone()],
                    },
                    MaybeReceiptEventContent::none(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                )
                .await
                .unwrap();
        }

        while !room_event_cache.pagination().run_backwards_once(20).await.unwrap().reached_start {}

        assert_eq!(
            event_ids(&room_event_cache).await,
            ["$e1", "$e2", "$e3", "$e4", "$e5", "$e6", "$e7", "$e8", "$e9"]
        );
    }

    /// Not part of the upstream SDK.
    #[async_test]
    async fn test_a_gap_that_was_filled_from_behind_changes_no_order() {
        for missing in [&[][..], &[5], &[4], &[7], &[4, 5], &[5, 7], &[4, 5, 6]] {
            check_gap_that_was_filled_from_behind(missing).await;
        }
    }

    async fn check_gap_that_was_filled_from_behind(missing: &[usize]) {
        use ruma::room_id;

        use crate::test_utils::mocks::MatrixMockServer;

        let server = MatrixMockServer::new().await;
        let room_id = room_id!("!r:localhost");
        let events =
            nine_events_on(&server, room_id, &[("before 9", Some("before 5"), 4..8, 1)]).await;

        // A gap can stay with its events behind it, when a room is opened and more
        // events are asked for. Some of them can be new, for example a redaction that
        // wasn't right before.
        let known = events
            .iter()
            .enumerate()
            .filter(|(index, _)| !missing.contains(index))
            .map(|(_, event)| event.clone())
            .collect();
        let event_cache_store = Arc::new(MemoryStore::new());
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::NewGapChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                        gap: Gap { token: "before 9".to_owned() },
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(1)),
                        new: ChunkIdentifier::new(2),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(2), 0),
                        items: known,
                    },
                ],
            )
            .await
            .unwrap();

        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;
        server.sync_joined_room(&client, room_id).await;
        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(room_id).await.unwrap();

        while !room_event_cache.pagination().run_backwards_once(20).await.unwrap().reached_start {}

        assert_eq!(
            event_ids(&room_event_cache).await,
            ["$e1", "$e2", "$e3", "$e4", "$e5", "$e6", "$e7", "$e8", "$e9"],
            "{missing:?} were missing"
        );
    }

    #[async_test]
    async fn test_reload_forgets_unsynced_sent_events() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let own_user_id = client.user_id().unwrap().to_owned();

        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id);
        let ev_x = f.text_msg("x").sender(User::Alice).event_id(event_id!("$x")).into_event();
        let ev_a = f.text_msg("a").sender(&own_user_id).event_id(event_id!("$a")).into_event();
        let ev_c = f.text_msg("c").sender(User::Alice).event_id(event_id!("$c")).into_event();

        sync_events(&room_event_cache, vec![ev_x.clone()]).await;
        room_event_cache.insert_sent_event_from_send_queue(ev_a.clone()).await.unwrap();

        // Everything is forgotten, and sync delivers `$a` again as a new event.
        let _ = room_event_cache
            .inner
            .state
            .write()
            .await
            .unwrap()
            .reload(ReloadPreprocessing::ForgetAll)
            .await
            .unwrap();
        sync_events(&room_event_cache, vec![ev_x, ev_a]).await;

        // `$a` isn't one of our unsynced sent events anymore: it stays in
        // place.
        sync_events(&room_event_cache, vec![ev_c]).await;
        assert_eq!(event_ids(&room_event_cache).await, ["$x", "$a", "$c"]);
    }

    #[async_test]
    async fn test_no_useless_gaps() {
        let room_id = TestRoom::Default;

        let client = MockClientBuilder::new(None).build().await;

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        let f = EventFactory::new().room(room_id).sender(User::Alice);

        // Propagate an update including a limited timeline with one message and
        // a prev-batch token.
        room_event_cache
            .handle_joined_room_update(
                Timeline {
                    limited: true,
                    prev_batch: Some("raclette".to_owned()),
                    events: vec![f.text_msg("hey yo").into_event()],
                },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // Just checking the generic update is correct.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(expected_room_id, room_id);
            }
        );
        assert!(generic_stream.is_empty());

        {
            let state = room_event_cache.inner.state.read().await.unwrap();

            let mut num_gaps = 0;
            let mut num_events = 0;

            for c in state.room_linked_chunk().chunks() {
                match c.content() {
                    ChunkContent::Items(items) => num_events += items.len(),
                    ChunkContent::Gap(_) => num_gaps += 1,
                }
            }

            // The limited sync unloads the chunk, so it will appear as if there
            // are only the events.
            assert_eq!(num_gaps, 0);
            assert_eq!(num_events, 1);
        }

        // But if I manually reload more of the chunk, the gap will be present.
        assert_matches!(
            room_event_cache.pagination().load_more_events_backwards().await.unwrap(),
            LoadMoreEventsBackwardsOutcome::Gap { .. }
        );

        {
            let state = room_event_cache.inner.state.read().await.unwrap();

            let mut num_gaps = 0;
            let mut num_events = 0;

            for c in state.room_linked_chunk().chunks() {
                match c.content() {
                    ChunkContent::Items(items) => num_events += items.len(),
                    ChunkContent::Gap(_) => num_gaps += 1,
                }
            }

            // The gap must have been stored.
            assert_eq!(num_gaps, 1);
            assert_eq!(num_events, 1);
        }

        // Now, propagate an update for another message, but the timeline isn't
        // limited this time.
        room_event_cache
            .handle_joined_room_update(
                Timeline {
                    limited: false,
                    prev_batch: Some("fondue".to_owned()),
                    events: vec![f.text_msg("sup").into_event()],
                },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // Just checking the generic update is correct.
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(expected_room_id, room_id);
            }
        );
        assert!(generic_stream.is_empty());

        {
            let state = room_event_cache.inner.state.read().await.unwrap();

            let mut num_gaps = 0;
            let mut num_events = 0;

            for c in state.room_linked_chunk().chunks() {
                match c.content() {
                    ChunkContent::Items(items) => num_events += items.len(),
                    ChunkContent::Gap(gap) => {
                        assert_eq!(gap.token, "raclette");
                        num_gaps += 1;
                    }
                }
            }

            // There's only the previous gap, no new ones.
            assert_eq!(num_gaps, 1);
            assert_eq!(num_events, 2);
        }
    }

    #[async_test]
    async fn test_shrink_to_last_chunk() {
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id);

        let evid1 = event_id!("$1");
        let evid2 = event_id!("$2");

        let ev1 = f.text_msg("hello world").sender(User::Alice).event_id(evid1).into_event();
        let ev2 = f.text_msg("howdy").sender(User::Bob).event_id(evid2).into_event();

        // Fill the event cache store with an initial linked chunk with 2 events
        // chunks.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![ev1],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev2],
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

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Sanity check: lazily loaded, so only includes one item at start.
        let (events, mut stream) = room_event_cache.subscribe().await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_id(), Some(evid2));
        assert!(stream.is_empty());

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        // Force loading the full linked chunk by back-paginating.
        let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(outcome.events[0].event_id(), Some(evid1));
        assert!(outcome.reached_start);

        // We also get an update about the loading from the store.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value } => {
            assert_eq!(value.event_id(), Some(evid1));
        });

        assert!(stream.is_empty());

        // Same for the generic update.
        assert_let_timeout!(
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) = generic_stream.recv()
        );
        assert_eq!(expected_room_id, room_id);
        assert!(generic_stream.is_empty());

        // Shrink the linked chunk to the last chunk.
        room_event_cache
            .inner
            .state
            .reload_no_preprocessing()
            .await
            .expect("shrinking should succeed");

        // We receive updates about the changes to the linked chunk.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );
        assert_eq!(diffs.len(), 2);
        assert_matches!(&diffs[0], VectorDiff::Clear);
        assert_matches!(&diffs[1], VectorDiff::Append { values} => {
            assert_eq!(values.len(), 1);
            assert_eq!(values[0].event_id(), Some(evid2));
        });

        assert!(stream.is_empty());

        // A generic update has been received.
        assert_let_timeout!(Ok(RoomEventCacheGenericUpdate { .. }) = generic_stream.recv());
        assert!(generic_stream.is_empty());

        // When reading the events, we do get only the last one.
        let events = room_event_cache.events().await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_id(), Some(evid2));

        // But if we back-paginate, we don't need access to network to find out
        // about the previous event.
        let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(outcome.events[0].event_id(), Some(evid1));
        assert!(outcome.reached_start);
    }

    #[async_test]
    async fn test_shrink_when_loading_the_last_chunk_fails() {
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id);

        let ev1 =
            f.text_msg("hello world").sender(User::Alice).event_id(event_id!("$1")).into_event();
        let ev2 = f.text_msg("howdy").sender(User::Bob).event_id(event_id!("$2")).into_event();

        // Fill the event cache store with an initial linked chunk with 2 events
        // chunks.
        let event_cache_store = ControlledMemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![ev1],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev2],
                    },
                ],
            )
            .await
            .unwrap();

        let client = MockClientBuilder::new(None)
            .on_builder({
                let event_cache_store = event_cache_store.clone();

                move |builder| {
                    builder.store_config(
                        StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                            .event_cache_store(event_cache_store),
                    )
                }
            })
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let events = room_event_cache.events().await.unwrap();
        assert_eq!(events.len(), 1);

        // Shrink while loading the last chunk fails. Not as upstream, where the
        // storage is cleared then: a disk that is busy for a moment doesn't cost
        // anybody their messages.
        event_cache_store.fail_next_last_chunk_load();
        assert!(room_event_cache.inner.state.reload_no_preprocessing().await.is_err());
        assert_eq!(room_event_cache.events().await.unwrap().len(), 1);

        event_cache_store.stop_failing_next_last_chunk_load();
        room_event_cache
            .inner
            .state
            .reload_no_preprocessing()
            .await
            .expect("shrinking should succeed");
        assert_eq!(room_event_cache.events().await.unwrap().len(), 1);

        // Everything is still there.
        let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(room_event_cache.events().await.unwrap().len(), 2);
    }

    #[async_test]
    async fn test_room_ordering() {
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id).sender(User::Alice);

        let evid1 = event_id!("$1");
        let evid2 = event_id!("$2");
        let evid3 = event_id!("$3");

        let ev1 = f.text_msg("hello world").event_id(evid1).into_event();
        let ev2 = f.text_msg("howdy").sender(User::Bob).event_id(evid2).into_event();
        let ev3 = f.text_msg("yo").event_id(evid3).into_event();

        // Fill the event cache store with an initial linked chunk with 2 events
        // chunks.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![ev1, ev2],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev3.clone()],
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

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let event_cache = client.event_cache().unwrap();

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Initially, the linked chunk only contains the last chunk, so only ev3
        // is loaded.
        {
            let state = room_event_cache.inner.state.read().await.unwrap();
            let room_linked_chunk = state.room_linked_chunk();

            // But we can get the order of ev1.
            assert_eq!(
                room_linked_chunk.event_order(Position::new(ChunkIdentifier::new(0), 0)),
                Some(0)
            );

            // And that of ev2 as well.
            assert_eq!(
                room_linked_chunk.event_order(Position::new(ChunkIdentifier::new(0), 1)),
                Some(1)
            );

            // ev3, which is loaded, also has a known ordering.
            let mut events = room_linked_chunk.events();
            let (pos, ev) = events.next().unwrap();
            assert_eq!(pos, Position::new(ChunkIdentifier::new(1), 0));
            assert_eq!(ev.event_id(), Some(evid3));
            assert_eq!(room_linked_chunk.event_order(pos), Some(2));

            // No other loaded events.
            assert!(events.next().is_none());
        }

        // Force loading the full linked chunk by back-paginating.
        let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert!(outcome.reached_start);

        // All events are now loaded, so their order is precisely their
        // enumerated index in a linear iteration.
        {
            let state = room_event_cache.inner.state.read().await.unwrap();
            let room_linked_chunk = state.room_linked_chunk();

            for (i, (pos, _)) in room_linked_chunk.events().enumerate() {
                assert_eq!(room_linked_chunk.event_order(pos), Some(i));
            }
        }

        // Handle a gappy sync with two events (including one duplicate, so
        // deduplication kicks in), so that the linked chunk is shrunk to the
        // last chunk, and that the linked chunk only contains the last two
        // events.
        let evid4 = event_id!("$4");
        room_event_cache
            .handle_joined_room_update(
                Timeline {
                    limited: true,
                    prev_batch: Some("fondue".to_owned()),
                    events: vec![ev3, f.text_msg("sup").event_id(evid4).into_event()],
                },
                MaybeReceiptEventContent::none(),
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        {
            let state = room_event_cache.inner.state.read().await.unwrap();
            let room_linked_chunk = state.room_linked_chunk();

            // After the shrink, only evid3 and evid4 are loaded.
            let mut events = room_linked_chunk.events();

            let (pos, ev) = events.next().unwrap();
            assert_eq!(ev.event_id(), Some(evid3));
            assert_eq!(room_linked_chunk.event_order(pos), Some(2));

            let (pos, ev) = events.next().unwrap();
            assert_eq!(ev.event_id(), Some(evid4));
            assert_eq!(room_linked_chunk.event_order(pos), Some(3));

            // No other loaded events.
            assert!(events.next().is_none());

            // But we can still get the order of previous events.
            assert_eq!(
                room_linked_chunk.event_order(Position::new(ChunkIdentifier::new(0), 0)),
                Some(0)
            );
            assert_eq!(
                room_linked_chunk.event_order(Position::new(ChunkIdentifier::new(0), 1)),
                Some(1)
            );

            // ev3 doesn't have an order with its previous position, since it's
            // been deduplicated.
            assert_eq!(
                room_linked_chunk.event_order(Position::new(ChunkIdentifier::new(1), 0)),
                None
            );
        }
    }

    #[async_test]
    async fn test_a_room_that_nobody_has_open_stays_small() {
        let room_id = TestRoom::Default;
        let client = MockClientBuilder::new(None).build().await;
        let event_cache = client.event_cache().unwrap();
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let fill = async |from: usize| {
            for i in from..from + 500 {
                let id = EventId::parse(format!("${i}")).unwrap();
                sync_events(&room_event_cache, vec![f.text_msg("hey").event_id(&id).into_event()])
                    .await;
            }
        };
        let unread = || client.get_room(room_id.into()).unwrap().num_unread_messages();
        fill(0).await;
        assert_eq!(unread(), 500);
        let in_memory = event_ids(&room_event_cache).await;
        assert!(in_memory.len() <= 256, "{} events in memory", in_memory.len());
        assert_eq!(in_memory.last().unwrap(), "$499");

        // Somebody who looks at it keeps what they have, and nothing is lost.
        let (events, stream) = room_event_cache.subscribe().await.unwrap();
        let before = events.len();
        fill(500).await;
        assert_eq!(event_ids(&room_event_cache).await.len(), before + 500);
        assert_eq!(unread(), 1000);
        let all = loop {
            let outcome = room_event_cache.pagination().run_backwards_once(200).await.unwrap();
            if outcome.reached_start || outcome.events.is_empty() {
                break event_ids(&room_event_cache).await;
            }
        };
        assert_eq!(all, (0..1000).map(|i| format!("${i}")).collect::<Vec<_>>());

        // Whoever opens it again right after that begins with the newest ones.
        drop(stream);
        let (events, _stream) = room_event_cache.subscribe().await.unwrap();
        assert!(events.len() <= 256, "{} events in memory", events.len());
    }

    #[async_test]
    async fn test_auto_shrink_after_all_subscribers_are_gone() {
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id);

        let evid1 = event_id!("$1");
        let evid2 = event_id!("$2");

        let ev1 = f.text_msg("hello world").sender(User::Alice).event_id(evid1).into_event();
        let ev2 = f.text_msg("howdy").sender(User::Bob).event_id(evid2).into_event();

        // Fill the event cache store with an initial linked chunk with 2 events
        // chunks.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![ev1],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev2],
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

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Sanity check: lazily loaded, so only includes one item at start.
        let (events1, mut stream1) = room_event_cache.subscribe().await.unwrap();
        assert_eq!(events1.len(), 1);
        assert_eq!(events1[0].event_id(), Some(evid2));
        assert!(stream1.is_empty());

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        // Force loading the full linked chunk by back-paginating.
        let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(outcome.events[0].event_id(), Some(evid1));
        assert!(outcome.reached_start);

        // We also get an update about the loading from the store. Ignore it,
        // for this test's sake.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream1.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value } => {
            assert_eq!(value.event_id(), Some(evid1));
        });

        assert!(stream1.is_empty());

        assert_let_timeout!(
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) = generic_stream.recv()
        );
        assert_eq!(expected_room_id, room_id);
        assert!(generic_stream.is_empty());

        // Have another subscriber. Since it's not the first one, and the
        // previous one loaded some more events, the second subscribers sees
        // them all.
        let (events2, stream2) = room_event_cache.subscribe().await.unwrap();
        assert_eq!(events2.len(), 2);
        assert_eq!(events2[0].event_id(), Some(evid1));
        assert_eq!(events2[1].event_id(), Some(evid2));
        assert!(stream2.is_empty());

        // Grab a receiver for testing no diffs is sent.
        let subscriber = {
            let state = room_event_cache.inner.state.read().await.unwrap();
            state.update_sender.new_room_receiver()
        };

        // Drop the first stream, and wait a bit.
        drop(stream1);
        yield_now().await;

        // The second stream remains undisturbed.
        assert!(stream2.is_empty());

        // Now drop the second stream, and wait a bit.
        drop(stream2);
        yield_now().await;

        // The linked chunk must have auto-shrunk by now.

        {
            // Check the inner state: there's no more shared auto-shrinker.
            let state = room_event_cache.inner.state.read().await.unwrap();
            assert_eq!(state.subscribers_handle().count(), 0);

            // No diff is sent when the linked chunk has auto-shrunk.
            assert!(subscriber.is_empty());
            assert!(generic_stream.is_empty());
        }

        // Getting the events will only give us the latest chunk.
        let events3 = room_event_cache.events().await.unwrap();
        assert_eq!(events3.len(), 1);
        assert_eq!(events3[0].event_id(), Some(evid2));
    }

    #[async_test]
    async fn test_rfind_map_event_in_memory_by() {
        let user_id = User::Default;
        let room_id = TestRoom::Default;

        let event_factory = EventFactory::new().room(room_id);

        let event_id_0 = event_id!("$ev0");
        let event_id_1 = event_id!("$ev1");
        let event_id_2 = event_id!("$ev2");
        let event_id_3 = event_id!("$ev3");

        let event_0 =
            event_factory.text_msg("hello").sender(User::Bob).event_id(event_id_0).into_event();
        let event_1 =
            event_factory.text_msg("world").sender(User::Alice).event_id(event_id_1).into_event();
        let event_2 =
            event_factory.text_msg("!").sender(User::Alice).event_id(event_id_2).into_event();
        let event_3 =
            event_factory.text_msg("eh!").sender(user_id).event_id(event_id_3).into_event();

        // Fill the event cache store with an initial linked chunk of 2 chunks,
        // and 4 events.
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![event_3],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![event_0, event_1, event_2],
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

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let event_cache = client.event_cache().unwrap();
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();

        // Look for an event from Bob: it must be `event_0`.
        assert_matches!(
            room_event_cache
                .rfind_map_event_in_memory_by(|event| {
                    (event.sender().is_some_and(|sender| sender == User::Bob)).then(|| event.event_id().map(ToOwned::to_owned))
                })
                .await,
            Ok(Some(event_id)) => {
                assert_eq!(event_id.as_deref(), Some(event_id_0));
            }
        );

        // Look for an event from Alice: it must be `event_2`, right before
        // `event_1` because events are looked for in reverse order.
        assert_matches!(
            room_event_cache
                .rfind_map_event_in_memory_by(|event| {
                    (event.sender().is_some_and(|sender| sender == User::Alice)).then(|| event.event_id().map(ToOwned::to_owned))
                })
                .await,
            Ok(Some(event_id)) => {
                assert_eq!(event_id.as_deref(), Some(event_id_2));
            }
        );

        // Look for an event that is inside the storage, but not loaded.
        assert!(
            room_event_cache
                .rfind_map_event_in_memory_by(|event| {
                    event
                        .sender()
                        .is_some_and(|sender| sender == user_id)
                        .then(|| event.event_id().map(ToOwned::to_owned))
                })
                .await
                .unwrap()
                .is_none()
        );

        // Look for an event that doesn't exist.
        assert!(
            room_event_cache.rfind_map_event_in_memory_by(|_| None::<()>).await.unwrap().is_none()
        );
    }

    #[async_test]
    async fn test_reload_when_dirty() {
        let user_id = User::Default;
        let room_id = TestRoom::Default;

        let event_factory = EventFactory::new().room(room_id).sender(user_id);

        let ev_id_0 = event_id!("$ev_0");
        let ev_id_1 = event_id!("$ev_1");

        let ev_0 = event_factory.text_msg("comté").event_id(ev_id_0).into_event();
        let ev_1 = event_factory.text_msg("morbier").event_id(ev_id_1).into_event();

        // Add events to the storage (shared by the two clients!).
        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![ev_0],
                    },
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(1), 0),
                        items: vec![ev_1],
                    },
                ],
            )
            .await
            .unwrap();

        // Client for the process 0.
        let client_p0 = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("process #0"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        // Client for the process 1.
        let client_p1 = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("process #1"))
                        .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Subscribe the event caches, and create the room.
        let (room_event_cache_p0, room_event_cache_p1) = {
            client_p0.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
            client_p1.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

            let (room_event_cache_p0, _drop_handles) =
                client_p0.event_cache().unwrap().room(room_id.into()).await.unwrap();
            let (room_event_cache_p1, _drop_handles) =
                client_p1.event_cache().unwrap().room(room_id.into()).await.unwrap();

            (room_event_cache_p0, room_event_cache_p1)
        };

        // Okay. We are ready for the test!
        //
        // First off, let's check `room_event_cache_p0` has access to the first
        // event loaded in-memory, then do a pagination, and see more events.
        let mut updates_stream_p0 = {
            let room_event_cache = &room_event_cache_p0;

            let (initial_updates, mut updates_stream) =
                room_event_cache_p0.subscribe().await.unwrap();

            // Initial updates contain `ev_id_1` only.
            assert_eq!(initial_updates.len(), 1);
            assert_eq!(initial_updates[0].event_id(), Some(ev_id_1));
            assert!(updates_stream.is_empty());

            // `ev_id_1` must be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_1).await);

            // `ev_id_0` must NOT be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_0).await.not());

            // Load one more event with a backpagination.
            room_event_cache.pagination().run_backwards_once(1).await.unwrap();

            // A new update for `ev_id_0` must be present.
            assert_matches!(
                updates_stream.recv().await.unwrap(),
                RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                    assert_eq!(diffs.len(), 1, "{diffs:#?}");
                    assert_matches!(
                        &diffs[0],
                        VectorDiff::Insert { index: 0, value: event } => {
                            assert_eq!(event.event_id(), Some(ev_id_0));
                        }
                    );
                }
            );

            // `ev_id_0` must now be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_0).await);

            updates_stream
        };

        // Second, let's check `room_event_cache_p1` has the same accesses.
        let mut updates_stream_p1 = {
            let room_event_cache = &room_event_cache_p1;
            let (initial_updates, mut updates_stream) =
                room_event_cache_p1.subscribe().await.unwrap();

            // Initial updates contain `ev_id_1` only.
            assert_eq!(initial_updates.len(), 1);
            assert_eq!(initial_updates[0].event_id(), Some(ev_id_1));
            assert!(updates_stream.is_empty());

            // `ev_id_1` must be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_1).await);

            // `ev_id_0` must NOT be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_0).await.not());

            // Load one more event with a backpagination.
            room_event_cache.pagination().run_backwards_once(1).await.unwrap();

            // A new update for `ev_id_0` must be present.
            assert_matches!(
                updates_stream.recv().await.unwrap(),
                RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                    assert_eq!(diffs.len(), 1, "{diffs:#?}");
                    assert_matches!(
                        &diffs[0],
                        VectorDiff::Insert { index: 0, value: event } => {
                            assert_eq!(event.event_id(), Some(ev_id_0));
                        }
                    );
                }
            );

            // `ev_id_0` must now be loaded in memory.
            assert!(event_loaded(room_event_cache, ev_id_0).await);

            updates_stream
        };

        // Do this a couple times, for the fun.
        for _ in 0..3 {
            // Third, because `room_event_cache_p1` has locked the store, the
            // lock is dirty for `room_event_cache_p0`, so it will shrink to its
            // last chunk!
            {
                let room_event_cache = &room_event_cache_p0;
                let updates_stream = &mut updates_stream_p0;

                // `ev_id_1` must be loaded in memory, just like before.
                assert!(event_loaded(room_event_cache, ev_id_1).await);

                // However, `ev_id_0` must NOT be loaded in memory. It WAS
                // loaded, but the state has been reloaded to its last chunk.
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                // Load one more event with a backpagination.
                room_event_cache.pagination().run_backwards_once(1).await.unwrap();

                // `ev_id_0` must now be loaded in memory.
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }

            // Fourth, because `room_event_cache_p0` has locked the store again,
            // the lock is dirty for `room_event_cache_p1` too!, so it will
            // shrink to its last chunk!
            {
                let room_event_cache = &room_event_cache_p1;
                let updates_stream = &mut updates_stream_p1;

                // `ev_id_1` must be loaded in memory, just like before.
                assert!(event_loaded(room_event_cache, ev_id_1).await);

                // However, `ev_id_0` must NOT be loaded in memory. It WAS
                // loaded, but the state has shrunk to its last chunk.
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                // Load one more event with a backpagination.
                room_event_cache.pagination().run_backwards_once(1).await.unwrap();

                // `ev_id_0` must now be loaded in memory.
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }
        }

        // Repeat that with an explicit read lock (so that we don't rely on
        // `event_loaded` to trigger the dirty detection).
        for _ in 0..3 {
            {
                let room_event_cache = &room_event_cache_p0;
                let updates_stream = &mut updates_stream_p0;

                let guard = room_event_cache.inner.state.read().await.unwrap();

                // Guard is kept alive, to ensure we can have multiple read
                // guards alive with a shared access. See
                // `RoomEventCacheStateLock::read` to learn more.

                // The lock is no longer marked as dirty, it's been cleaned.
                assert!(guard.is_dirty().not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                assert!(event_loaded(room_event_cache, ev_id_1).await);
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                // Ensure `guard` is alive up to this point (in case this test
                // is refactored, I want to make this super explicit).
                //
                // We drop need to drop it before the pagination because the
                // pagination needs to obtain a write lock.
                drop(guard);

                room_event_cache.pagination().run_backwards_once(1).await.unwrap();
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }

            {
                let room_event_cache = &room_event_cache_p1;
                let updates_stream = &mut updates_stream_p1;

                let guard = room_event_cache.inner.state.read().await.unwrap();

                // Guard is kept alive, to ensure we can have multiple read
                // guards alive with a shared access.

                // The lock is no longer marked as dirty, it's been cleaned.
                assert!(guard.is_dirty().not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                assert!(event_loaded(room_event_cache, ev_id_1).await);
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                // Ensure `guard` is alive up to this point (in case this test
                // is refactored, I want to make this super explicit).
                //
                // We drop need to drop it before the pagination because the
                // pagination needs to obtain a write lock.
                drop(guard);

                room_event_cache.pagination().run_backwards_once(1).await.unwrap();
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }
        }

        // Repeat that with an explicit write lock.
        for _ in 0..3 {
            {
                let room_event_cache = &room_event_cache_p0;
                let updates_stream = &mut updates_stream_p0;

                let guard = room_event_cache.inner.state.write().await.unwrap();

                // The lock is no longer marked as dirty, it's been cleaned.
                assert!(guard.is_dirty().not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                // Guard isn't kept alive, otherwise `event_loaded` couldn't run
                // because it needs to obtain a read lock.
                drop(guard);

                assert!(event_loaded(room_event_cache, ev_id_1).await);
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                room_event_cache.pagination().run_backwards_once(1).await.unwrap();
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }

            {
                let room_event_cache = &room_event_cache_p1;
                let updates_stream = &mut updates_stream_p1;

                let guard = room_event_cache.inner.state.write().await.unwrap();

                // The lock is no longer marked as dirty, it's been cleaned.
                assert!(guard.is_dirty().not());

                // The reload can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 2, "{diffs:#?}");
                        assert_matches!(&diffs[0], VectorDiff::Clear);
                        assert_matches!(
                            &diffs[1],
                            VectorDiff::Append { values: events } => {
                                assert_eq!(events.len(), 1);
                                assert_eq!(events[0].event_id(), Some(ev_id_1));
                            }
                        );
                    }
                );

                // Guard isn't kept alive, otherwise `event_loaded` couldn't run
                // because it needs to obtain a read lock.
                drop(guard);

                assert!(event_loaded(room_event_cache, ev_id_1).await);
                assert!(event_loaded(room_event_cache, ev_id_0).await.not());

                room_event_cache.pagination().run_backwards_once(1).await.unwrap();
                assert!(event_loaded(room_event_cache, ev_id_0).await);

                // The pagination can be observed via the updates too.
                assert_matches!(
                    updates_stream.recv().await.unwrap(),
                    RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
                        assert_eq!(diffs.len(), 1, "{diffs:#?}");
                        assert_matches!(
                            &diffs[0],
                            VectorDiff::Insert { index: 0, value: event } => {
                                assert_eq!(event.event_id(), Some(ev_id_0));
                            }
                        );
                    }
                );
            }
        }
    }

    #[async_test]
    async fn test_load_when_dirty() {
        let room_id_0 = TestRoom::Default;
        let room_id_1 = TestRoom::Other;

        // The storage shared by the two clients.
        let event_cache_store = MemoryStore::new();

        // Client for the process 0.
        let client_p0 = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("process #0"))
                        .event_cache_store(event_cache_store.clone()),
                )
            })
            .build()
            .await;

        // Client for the process 1.
        let client_p1 = MockClientBuilder::new(None)
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("process #1"))
                        .event_cache_store(event_cache_store),
                )
            })
            .build()
            .await;

        // Subscribe the event caches, and create the room.
        let (room_event_cache_0_p0, room_event_cache_0_p1) = {
            client_p0.base_client().get_or_create_room(room_id_0.into(), RoomState::Joined);
            client_p0.base_client().get_or_create_room(room_id_1.into(), RoomState::Joined);

            client_p1.base_client().get_or_create_room(room_id_0.into(), RoomState::Joined);
            client_p1.base_client().get_or_create_room(room_id_1.into(), RoomState::Joined);

            let (room_event_cache_0_p0, _drop_handles) =
                client_p0.event_cache().unwrap().room(room_id_0.into()).await.unwrap();
            let (room_event_cache_0_p1, _drop_handles) =
                client_p1.event_cache().unwrap().room(room_id_0.into()).await.unwrap();

            (room_event_cache_0_p0, room_event_cache_0_p1)
        };

        // Let's make the cross-process lock over the store dirty.
        {
            drop(room_event_cache_0_p0.inner.state.read().await.unwrap());
            drop(room_event_cache_0_p1.inner.state.read().await.unwrap());
        }

        // Create the `RoomEventCache` for `room_id_1`. During its creation, the
        // cross-process lock over the store MUST be dirty, which makes no
        // difference as a clean one: the state is just loaded, not reloaded.
        let (room_event_cache_1_p0, _) =
            client_p0.event_cache().unwrap().room(room_id_1.into()).await.unwrap();

        // Check the lock isn't dirty because it's been cleared.
        {
            let guard = room_event_cache_1_p0.inner.state.read().await.unwrap();
            assert!(guard.is_dirty().not());
        }

        // The only way to test this behaviour is to see that the dirty block in
        // `RoomEventCacheStateLock` is covered by this test.
    }

    #[async_test]
    async fn test_uniq_read_marker() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = TestRoom::Default;
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let event_cache = client.event_cache().unwrap();

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        let (events, mut stream) = room_event_cache.subscribe().await.unwrap();

        assert!(events.is_empty());

        // When sending multiple times the same read marker event,…
        let read_marker_event = Raw::from_json_string(
            json!({
                "content": {
                    "event_id": "$crepe:saucisse.bzh"
                },
                "room_id": room_id,
                "type": "m.fully_read"
            })
            .to_string(),
        )
        .unwrap();
        let account_data = vec![read_marker_event; 100];

        room_event_cache
            .handle_joined_room_update(
                Default::default(),
                MaybeReceiptEventContent::none(),
                account_data,
                Default::default(),
                Default::default(),
            )
            .await
            .unwrap();

        // … there's only one read marker update.
        assert_matches!(
            stream.recv().await.unwrap(),
            RoomEventCacheUpdate::MoveReadMarkerTo { .. }
        );

        assert!(stream.recv().now_or_never().is_none());

        // None, because an account data doesn't trigger a generic update.
        assert!(generic_stream.recv().now_or_never().is_none());
    }

    async fn event_loaded(room_event_cache: &RoomEventCache, event_id: &EventId) -> bool {
        room_event_cache
            .rfind_map_event_in_memory_by(|event| {
                (event.event_id() == Some(event_id)).then_some(())
            })
            .await
            .unwrap()
            .is_some()
    }
}
