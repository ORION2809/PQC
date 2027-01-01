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

use std::collections::BTreeMap;

use matrix_sdk_base::{
    deserialized_responses::{AmbiguityChange, ThreadSummary},
    event_cache::{Event, Gap},
    linked_chunk::{self, OwnedLinkedChunkId},
};
use ruma::{
    OwnedEventId, OwnedMxcUri, OwnedRoomId, OwnedUserId, RoomId,
    events::receipt::ReceiptEventContent,
};
use tokio::sync::broadcast::{Receiver, Sender};

use super::super::TimelineVectorDiffs;

/// An update related to events happened in a room.
#[derive(Debug, Clone)]
pub enum RoomEventCacheUpdate {
    /// The fully read marker has moved to a different event.
    MoveReadMarkerTo {
        /// Event at which the read marker is now pointing.
        event_id: OwnedEventId,
    },

    /// The members have changed.
    UpdateMembers {
        /// Collection of ambiguity changes that room member events trigger.
        ///
        /// This is a map of event ID of the `m.room.member` event to the
        /// details of the ambiguity change.
        ambiguity_changes: BTreeMap<OwnedEventId, AmbiguityChange>,

        /// Collection of avatar changes that room member events trigger.
        avatar_changes: Option<BTreeMap<OwnedUserId, Option<OwnedMxcUri>>>,
    },

    /// The room has received updates for the timeline as _diffs_.
    UpdateTimelineEvents(TimelineVectorDiffs),

    /// An event, which is a thread root, has received an update for its thread
    /// summary.
    UpdateThreadSummary {
        /// The event ID of the thread root.
        ///
        /// Also called _thread ID_.
        thread_root: OwnedEventId,

        /// The updated thread summary.
        thread_summary: ThreadSummary,
    },

    /// The room has received a new read receipt event.
    AddReadReceiptEvent {
        /// The event containing the receipts.
        event: ReceiptEventContent,
    },
}

/// Represents a timeline update of a room. It hides the details of
/// [`RoomEventCacheUpdate`] by being more generic.
///
/// This is used by [`EventCache::subscribe_to_room_generic_updates`][0]. Please
/// read it to learn more about the motivation behind this type.
///
/// [0]: super::super::super::EventCache::subscribe_to_room_generic_updates
#[derive(Clone, Debug)]
pub struct RoomEventCacheGenericUpdate {
    /// The room ID owning the timeline.
    pub room_id: OwnedRoomId,
}

/// An update being triggered when events change in the persisted event cache
/// for any room.
#[derive(Clone, Debug)]
pub struct RoomEventCacheLinkedChunkUpdate {
    /// The linked chunk affected by the update.
    pub linked_chunk_id: OwnedLinkedChunkId,

    /// A vector of all the linked chunk updates that happened during this event
    /// cache update.
    pub updates: Vec<linked_chunk::Update<Event, Gap>>,
}

impl RoomEventCacheLinkedChunkUpdate {
    /// Return all the new events propagated by this update, in topological
    /// order.
    pub fn events(self) -> impl DoubleEndedIterator<Item = Event> {
        use itertools::Either;
        self.updates.into_iter().flat_map(|update| match update {
            linked_chunk::Update::PushItems { items, .. } => {
                Either::Left(Either::Left(items.into_iter()))
            }
            linked_chunk::Update::ReplaceItem { item, .. } => {
                Either::Left(Either::Right(std::iter::once(item)))
            }
            linked_chunk::Update::RemoveItem { .. }
            | linked_chunk::Update::DetachLastItems { .. }
            | linked_chunk::Update::StartReattachItems
            | linked_chunk::Update::EndReattachItems
            | linked_chunk::Update::NewItemsChunk { .. }
            | linked_chunk::Update::NewGapChunk { .. }
            | linked_chunk::Update::RemoveChunk(..)
            | linked_chunk::Update::Clear => {
                // All these updates don't contain any new event.
                Either::Right(std::iter::empty())
            }
        })
    }
}

/// Sends [`RoomEventCacheLinkedChunkUpdate`]s to their observers.
///
/// The search index gets its own unbounded channel: a broadcast receiver that
/// lags behind drops updates, whose events would then never get indexed.
#[derive(Clone, Debug)]
pub struct LinkedChunkUpdateSender {
    sender: Sender<RoomEventCacheLinkedChunkUpdate>,

    #[cfg(feature = "experimental-search")]
    search_index_sender: tokio::sync::mpsc::UnboundedSender<(OwnedRoomId, Vec<Event>)>,

    /// Not part of the upstream SDK: the same for the app.
    #[cfg(feature = "experimental-search")]
    stored_events_sender: Sender<(OwnedRoomId, Vec<Event>)>,
    #[cfg(feature = "experimental-search")]
    unseen: std::sync::Arc<Unseen>,
}

/// Not part of the upstream SDK: who has yet to look at how many batches of
/// events of a room.
#[cfg(feature = "experimental-search")]
#[derive(Clone, Debug, Default)]
struct Batches {
    app: usize,
    index: usize,
    /// Which events are in them. Nothing if it isn't known, or if they're too
    /// many: then it can be any event of the room.
    events: Option<Vec<OwnedEventId>>,
}

/// So many events are looked up one by one after a start. With more of them it
/// takes as long to go through the whole room.
#[cfg(feature = "experimental-search")]
const MOST_EVENTS: usize = 300;

/// Not part of the upstream SDK: the rooms with events that were stored, or
/// are about to be, and that the app hasn't looked at yet, or the search index
/// doesn't have.
///
/// The list is in the state store before the events are in theirs. So if the
/// process ends in between, the next start finds out.
#[cfg(feature = "experimental-search")]
#[derive(Debug)]
struct Unseen {
    client: crate::client::WeakClient,
    /// How many batches of each room are under way.
    rooms: tokio::sync::Mutex<BTreeMap<OwnedRoomId, Batches>>,
}

#[cfg(feature = "experimental-search")]
impl Unseen {
    const KEY: &[u8] = b"stored_events_unseen";

    fn key_of(room_id: &RoomId) -> Vec<u8> {
        [Self::KEY, b".", room_id.as_bytes()].concat()
    }

    /// Which events of a room weren't looked at when the process ended.
    async fn load_events(&self, room_id: &RoomId) -> Option<Vec<OwnedEventId>> {
        let client = self.client.get()?;
        let saved = client.state_store().get_custom_value(&Self::key_of(room_id)).await;
        serde_json::from_slice::<Option<_>>(&saved.ok()??).ok()?
    }

    async fn save_events(&self, room_id: &RoomId, events: &Option<Vec<OwnedEventId>>) {
        let Some(client) = self.client.get() else { return };
        let events = serde_json::to_vec(events).expect("a list of names");
        let store = client.state_store();
        if let Err(error) = store.set_custom_value_no_read(&Self::key_of(room_id), events).await {
            tracing::warn!("Couldn't note which events are being stored: {error}");
            // What stands there now belongs to another time.
            let _ = store.remove_custom_value(&Self::key_of(room_id)).await;
        }
    }

    async fn load(&self) -> Vec<OwnedRoomId> {
        let Some(client) = self.client.get() else { return vec![] };
        let saved = client.state_store().get_custom_value(Self::KEY).await;
        let saved = saved.ok().flatten();
        saved.and_then(|saved| serde_json::from_slice(&saved).ok()).unwrap_or_default()
    }

    async fn save(&self, rooms: &BTreeMap<OwnedRoomId, Batches>) {
        let Some(client) = self.client.get() else { return };
        let list = serde_json::to_vec(&rooms.keys().collect::<Vec<_>>()).expect("a list of names");
        if let Err(error) = client.state_store().set_custom_value_no_read(Self::KEY, list).await {
            tracing::warn!("Couldn't note that events are being stored: {error}");
        }
    }
}

impl LinkedChunkUpdateSender {
    /// Create a new [`LinkedChunkUpdateSender`], sending room events to be
    /// indexed to `search_index_sender`.
    pub fn new(
        #[cfg(feature = "experimental-search")]
        search_index_sender: tokio::sync::mpsc::UnboundedSender<(OwnedRoomId, Vec<Event>)>,
        #[cfg(feature = "experimental-search")] client: crate::client::WeakClient,
    ) -> Self {
        Self {
            sender: Sender::new(128),
            #[cfg(feature = "experimental-search")]
            search_index_sender,
            #[cfg(feature = "experimental-search")]
            stored_events_sender: Sender::new(1024),
            #[cfg(feature = "experimental-search")]
            unseen: std::sync::Arc::new(Unseen { client, rooms: Default::default() }),
        }
    }

    /// To be called before events of a room are stored. Each call needs
    /// [`Self::send_to_search_index`] or [`Self::stored_nothing`] afterwards.
    ///
    /// `events`: which ones, if all of them can be found in the store afterwards.
    #[cfg(feature = "experimental-search")]
    pub async fn will_store(&self, room_id: &RoomId, events: Option<Vec<OwnedEventId>>) {
        if self.stored_events_sender.receiver_count() == 0 {
            return;
        }
        let mut rooms = self.unseen.rooms.lock().await;
        let is_new = !rooms.contains_key(room_id);
        let batches = rooms.entry(room_id.to_owned()).or_default();
        batches.app += 1;
        batches.index += 1;
        let knew_them = is_new || batches.events.is_some();
        if is_new {
            batches.events = events;
        } else if let Some(before) = &mut batches.events {
            match events {
                Some(more) if before.len() + more.len() <= MOST_EVENTS => before.extend(more),
                _ => batches.events = None,
            }
        }
        if knew_them {
            self.unseen.save_events(room_id, &batches.events).await;
        }
        if is_new {
            self.unseen.save(&rooms).await;
        }
    }

    /// There was nothing to store after all, or it couldn't be stored.
    #[cfg(feature = "experimental-search")]
    pub async fn stored_nothing(&self, room_id: &RoomId) {
        self.are_done(room_id, Batches { app: 1, index: 1, events: None }).await;
    }

    /// Whoever subscribed is done with one batch of events of this room.
    #[cfg(feature = "experimental-search")]
    pub async fn has_seen(&self, room_id: &RoomId) {
        self.are_done(room_id, Batches { app: 1, index: 0, events: None }).await;
    }

    /// The rooms that whoever subscribed isn't done with, and with how many
    /// batches of each. For when they couldn't keep up, and some got lost.
    #[cfg(feature = "experimental-search")]
    pub async fn not_seen_yet(&self) -> Vec<(OwnedRoomId, usize)> {
        let rooms = self.unseen.rooms.lock().await;
        rooms
            .iter()
            .filter(|(_, batches)| batches.app > 0)
            .map(|(room, batches)| (room.clone(), batches.app))
            .collect()
    }

    /// The same as [`Self::has_seen`] for several batches.
    #[cfg(feature = "experimental-search")]
    pub async fn has_seen_all(&self, room_id: &RoomId, batches: usize) {
        self.are_done(room_id, Batches { app: batches, index: 0, events: None }).await;
    }

    /// The search index has so many batches of events of this room.
    #[cfg(feature = "experimental-search")]
    pub async fn has_indexed(&self, room_id: &RoomId, batches: usize) {
        self.are_done(room_id, Batches { app: 0, index: batches, events: None }).await;
    }

    /// Whether nobody has anything left to do for this room.
    #[cfg(all(test, feature = "experimental-search"))]
    pub async fn is_done_with(&self, room_id: &RoomId) -> bool {
        !self.unseen.rooms.lock().await.contains_key(room_id)
    }

    /// As if the process had ended.
    #[cfg(all(test, feature = "experimental-search"))]
    pub async fn forget_what_is_under_way(&self) {
        self.unseen.rooms.lock().await.clear();
    }

    #[cfg(feature = "experimental-search")]
    async fn are_done(&self, room_id: &RoomId, done: Batches) {
        let mut rooms = self.unseen.rooms.lock().await;
        let Some(batches) = rooms.get_mut(room_id) else { return };
        batches.app = batches.app.saturating_sub(done.app);
        batches.index = batches.index.saturating_sub(done.index);
        if batches.app == 0 && batches.index == 0 {
            rooms.remove(room_id);
            self.unseen.save(&rooms).await;
        }
    }

    /// Whether the search index has yet to take something that is stored.
    #[cfg(feature = "experimental-search")]
    pub async fn is_index_behind(&self) -> bool {
        self.unseen.rooms.lock().await.values().any(|batches| batches.index > 0)
    }

    /// The search index gets all events of these rooms once more, also if the
    /// process ends before that.
    #[cfg(feature = "experimental-search")]
    pub async fn index_again(&self, all: Vec<OwnedRoomId>) {
        let mut rooms = self.unseen.rooms.lock().await;
        for room in &all {
            let batches = rooms.entry(room.clone()).or_default();
            batches.index += 1;
            batches.events = None;
            self.unseen.save_events(room, &None).await;
        }
        self.unseen.save(&rooms).await;
        for room in all {
            let _ = self.search_index_sender.send((room, Vec::new()));
        }
    }

    /// The rooms that weren't looked at when the process ended, and which of
    /// their events, if that's known.
    ///
    /// They stay on the list, with one more batch each. Each needs
    /// [`Self::send_to_search_index`], [`Self::stored_nothing`] or
    /// [`Self::index_all_of`] now.
    #[cfg(feature = "experimental-search")]
    pub async fn unseen_from_before(&self) -> Vec<(OwnedRoomId, Option<Vec<OwnedEventId>>)> {
        let mut rooms = self.unseen.rooms.lock().await;
        let mut before = Vec::new();
        for room in self.unseen.load().await {
            // Something new can have come already, and what was noted with it replaced the older note.
            let is_new = !rooms.contains_key(&room);
            let events = if is_new { self.unseen.load_events(&room).await } else { None };
            let batches = rooms.entry(room.clone()).or_default();
            batches.app += 1;
            batches.index += 1;
            batches.events = events.clone();
            if !is_new {
                self.unseen.save_events(&room, &None).await;
            }
            before.push((room, events));
        }
        before
    }

    /// One batch of this room is all that is stored of it.
    #[cfg(feature = "experimental-search")]
    pub fn index_all_of(&self, room_id: OwnedRoomId) {
        // Nothing in particular means all.
        let _ = self.search_index_sender.send((room_id, Vec::new()));
    }

    /// Send an update to all the observers.
    pub fn send(&self, update: RoomEventCacheLinkedChunkUpdate) {
        #[cfg(feature = "experimental-search")]
        if let OwnedLinkedChunkId::Room(room_id) = &update.linked_chunk_id {
            self.send_to_search_index(room_id.clone(), update.clone().events().collect());
        }

        let _ = self.sender.send(update);
    }

    /// Send events of a room to the search index and the app only.
    #[cfg(feature = "experimental-search")]
    pub fn send_to_search_index(&self, room_id: OwnedRoomId, events: Vec<Event>) {
        if !events.is_empty() {
            let _ = self.stored_events_sender.send((room_id.clone(), events.clone()));
            let _ = self.search_index_sender.send((room_id, events));
        }
    }

    /// Subscribe to the events that are sent to the search index.
    #[cfg(feature = "experimental-search")]
    pub fn subscribe_to_stored_events(&self) -> Receiver<(OwnedRoomId, Vec<Event>)> {
        self.stored_events_sender.subscribe()
    }

    /// Subscribe to the updates.
    pub fn subscribe(&self) -> Receiver<RoomEventCacheLinkedChunkUpdate> {
        self.sender.subscribe()
    }
}

/// A small type to send updates in all channels.
#[derive(Clone)]
pub struct RoomEventCacheUpdateSender {
    room_sender: Sender<RoomEventCacheUpdate>,
    generic_sender: Sender<RoomEventCacheGenericUpdate>,
}

impl RoomEventCacheUpdateSender {
    /// Create a new [`RoomEventCacheUpdateSender`].
    pub fn new(generic_sender: Sender<RoomEventCacheGenericUpdate>) -> Self {
        Self { room_sender: Sender::new(32), generic_sender }
    }

    /// Send a [`RoomEventCacheUpdate`] and an optional
    /// [`RoomEventCacheGenericUpdate`].
    pub fn send(
        &self,
        room_update: RoomEventCacheUpdate,
        generic_update: Option<RoomEventCacheGenericUpdate>,
    ) {
        let _ = self.room_sender.send(room_update);

        if let Some(generic_update) = generic_update {
            let _ = self.generic_sender.send(generic_update);
        }
    }

    /// Get the generic update sender.
    pub(in super::super) fn generic_update_sender(&self) -> &Sender<RoomEventCacheGenericUpdate> {
        &self.generic_sender
    }

    /// Create a new [`Receiver`] of [`RoomEventCacheUpdate`].
    pub(super) fn new_room_receiver(&self) -> Receiver<RoomEventCacheUpdate> {
        self.room_sender.subscribe()
    }
}
