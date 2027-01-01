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

//! The event cache is an abstraction layer, sitting between the Rust SDK and a
//! final client, that acts as a global observer of all the rooms, gathering and
//! inferring some extra useful information about each room. In particular, this
//! doesn't require subscribing to a specific room to get access to this
//! information.
//!
//! It's intended to be fast, robust and easy to maintain, having learned from
//! previous endeavours at implementing middle to high level features elsewhere
//! in the SDK, notably in the UI's Timeline object.
//!
//! See the [github issue](https://github.com/matrix-org/matrix-rust-sdk/issues/3058) for more
//! details about the historical reasons that led us to start writing this.

#![forbid(missing_docs)]

use std::{
    collections::HashMap,
    fmt,
    num::NonZeroUsize,
    ops::Deref,
    sync::{
        Arc, OnceLock, RwLock as StdRwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use matrix_sdk_base::{
    cross_process_lock::{CrossProcessLockError, MappedCrossProcessLockState},
    event_cache::{
        store::{EventCacheStoreError, EventCacheStoreLock},
        thread::ThreadInfo,
    },
    linked_chunk::lazy_loader::LazyLoaderError,
    sync::{JoinedRoomUpdate, RoomUpdates, Timeline},
    task_monitor::BackgroundTaskHandle,
};
use ruma::{EventId, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, uint};
use tokio::sync::{
    OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
    broadcast::{Receiver, Sender, channel},
    mpsc,
};
use tracing::{debug, error, info, instrument, trace, warn};

use crate::{
    Client,
    client::{ClientInner, WeakClient},
    event_cache::caches::room::LinkedChunkUpdateSender,
    paginators::PaginatorError,
    room::{MessagesOptions, Room},
};

pub(crate) mod back_pagination_queue;
mod caches;
mod deduplicator;
pub(crate) mod edits;
#[cfg(feature = "post-quantum")]
mod known_events;
#[cfg(feature = "post-quantum")]
mod missed_changes;
mod persistence;
#[cfg(feature = "e2e-encryption")]
mod redecryptor;
mod search_backfill;
mod states;
mod tasks;

#[cfg(feature = "e2e-encryption")]
#[cfg(feature = "post-quantum")]
pub(crate) use known_events::names_here;
#[cfg(feature = "post-quantum")]
pub use known_events::{TOLD_DELETION, waiting::Deletion};
pub use redecryptor::{DecryptionRetryRequest, RedecryptorReport};

pub(crate) use self::caches::room::RFindMapOutcome;
pub use self::{
    back_pagination_queue::{BackPaginationQueue, History},
    caches::{
        TimelineVectorDiffs,
        event_focused::{EventFocusThreadMode, EventFocusedCache, EventFocusedCacheKey},
        pagination::{BackPaginationOutcome, PaginationStatus},
        pinned_events::PinnedEventsCache,
        read_receipts::shows_reading,
        room::{
            RoomEventCache, RoomEventCacheGenericUpdate, RoomEventCacheUpdate,
            pagination::RoomPagination,
        },
        subscriber::Subscriber,
        thread::{ThreadEventCache, ThreadEventCacheUpdate, pagination::ThreadPagination},
    },
    search_backfill::SearchBackfillStrategy,
};
use self::{
    caches::{Caches, room::RoomEventCacheLinkedChunkUpdate, subscriber::AutoShrinkMessage},
    states::StateLock,
};

/// An error observed in the [`EventCache`].
#[derive(thiserror::Error, Clone, Debug)]
pub enum EventCacheError {
    /// Room cache is not found.
    #[error("Room cache `{room_id}` is not found.")]
    RoomNotFound {
        /// The room ID.
        room_id: OwnedRoomId,
    },

    /// Thread cache is not found.
    #[error("Thread cache `{thread_id}` of room `{room_id}` is not found.")]
    ThreadNotFound {
        /// The room ID of the thread.
        room_id: OwnedRoomId,

        /// The thread root event ID.
        thread_id: OwnedEventId,
    },

    /// Pinned-events cache are not found.
    #[error("Pinned-events cache for room `{room_id}` are not found.")]
    PinnedEventsNotFound {
        /// The room ID of the pinned-events.
        room_id: OwnedRoomId,
    },

    /// Event-focused cache is not found.
    #[error("Event-focused cache `{event_focused_id:?}` of room `{room_id}` is not found.")]
    EventFocusedNotFound {
        /// The room ID of the thread.
        room_id: OwnedRoomId,

        /// The thread root event ID.
        event_focused_id: EventFocusedCacheKey,
    },

    /// A new cache was inserted at an occupied place, i.e. where an existing
    /// cache state was present.
    #[error("The state of a cache is not found")]
    CacheStateAlreadyExists,

    /// An error has been observed while back- or forward- paginating.
    #[error(transparent)]
    PaginationError(Arc<crate::Error>),

    /// The task that ran a pagination ended before the pagination did.
    #[error("The pagination stopped before it was over.")]
    PaginationStopped,

    /// An error has been observed while initiating an event-focused timeline.
    #[error(transparent)]
    InitialPaginationError(#[from] PaginatorError),

    /// An error happening when interacting with storage.
    #[error(transparent)]
    Storage(#[from] EventCacheStoreError),

    /// An error happening when attempting to (cross-process) lock storage.
    #[error(transparent)]
    LockingStorage(#[from] CrossProcessLockError),

    /// The [`EventCache`] owns a weak reference to the [`Client`] it pertains
    /// to. It's possible this weak reference points to nothing anymore, at
    /// times where we try to use the client.
    #[error("The owning client of the event cache has been dropped.")]
    ClientDropped,

    /// An error happening when interacting with the [`LinkedChunk`]'s lazy
    /// loader.
    ///
    /// [`LinkedChunk`]: matrix_sdk_common::linked_chunk::LinkedChunk
    #[error(transparent)]
    LinkedChunkLoader(#[from] LazyLoaderError),

    /// An error happened when trying to load pinned events; none of them could
    /// be loaded, which would otherwise result in an empty pinned events list,
    /// incorrectly.
    #[error("Unable to load any of the pinned events.")]
    UnableToLoadPinnedEvents,

    /// An error happened when reading the metadata of a linked chunk, upon
    /// reload.
    #[error("the linked chunk metadata is invalid: {details}")]
    InvalidLinkedChunkMetadata {
        /// A string containing details about the error.
        details: String,
    },
}

/// A result using the [`EventCacheError`].
pub type Result<T> = std::result::Result<T, EventCacheError>;

/// Hold handles to the tasks spawn by a [`EventCache`].
pub struct EventCacheDropHandles {
    /// Task that listens to updates to the user's ignored list.
    ignore_user_list_update_task: BackgroundTaskHandle,

    /// The task used to automatically shrink the linked chunks.
    auto_shrink_linked_chunk_task: BackgroundTaskHandle,

    /// A background task listening to room and send queue updates, and
    /// automatically subscribing the user to threads when needed, based on the
    /// semantics of MSC4306.
    ///
    /// One important constraint is that there is only one such task per
    /// [`EventCache`], so it does listen to _all_ rooms at the same time.
    thread_subscriber_task: BackgroundTaskHandle,

    /// A background task listening to room updates, and automatically handling
    /// search index operations add/remove/edit depending on the event type.
    ///
    /// One important constraint is that there is only one such task per
    /// [`EventCache`], so it does listen to _all_ rooms at the same time.
    #[cfg(feature = "experimental-search")]
    search_indexing_task: BackgroundTaskHandle,

    /// The task used to automatically redecrypt UTDs.
    #[cfg(feature = "e2e-encryption")]
    redecryptor: OnceLock<redecryptor::Redecryptor>,

    /// Whether [`EventCacheDropHandles::abort_all`] has been called, in which
    /// case no task must be spawned anymore.
    is_shut_down: AtomicBool,
}

impl EventCacheDropHandles {
    fn new(
        event_cache_inner: &Arc<EventCacheInner>,
        event_cache_config: RwLockReadGuard<'_, EventCacheConfig>,
        auto_shrink_receiver: mpsc::Receiver<AutoShrinkMessage>,
        #[cfg(feature = "experimental-search")] search_index_receiver: mpsc::UnboundedReceiver<(
            OwnedRoomId,
            Vec<matrix_sdk_base::event_cache::Event>,
        )>,
        client: Client,
    ) -> Self {
        let task_monitor = client.task_monitor();

        let ignore_user_list_update_task = task_monitor
            .spawn_infinite_task(
                "event_cache::ignore_user_list_update_task",
                tasks::ignore_user_list_update_task(
                    event_cache_inner.clone(),
                    client.subscribe_to_ignore_user_list_changes(),
                ),
            )
            .abort_on_drop();

        let auto_shrink_linked_chunk_task = task_monitor
            .spawn_infinite_task(
                "event_cache::auto_shrink_linked_chunk_task",
                tasks::auto_shrink_linked_chunk_task(
                    Arc::downgrade(event_cache_inner),
                    auto_shrink_receiver,
                ),
            )
            .abort_on_drop();

        let thread_subscriber_task = client
            .task_monitor()
            .spawn_infinite_task(
                "event_cache::thread_subscriber",
                tasks::thread_subscriber_task(
                    event_cache_inner.client.clone(),
                    event_cache_inner.linked_chunk_update_sender.clone(),
                    event_cache_inner.thread_subscriber_sender.clone(),
                ),
            )
            .abort_on_drop();

        #[cfg(feature = "experimental-search")]
        let search_indexing_task = client
            .task_monitor()
            .spawn_infinite_task(
                "event_cache::search_indexing",
                tasks::search_indexing_task(
                    event_cache_inner.client.clone(),
                    search_index_receiver,
                ),
            )
            .abort_on_drop();

        if event_cache_inner.enable_automatic_back_pagination {
            // Deferred initialization of the shared back-pagination queue.
            trace!("spawning the back-pagination queue");
            let max_concurrent = event_cache_config.max_concurrent_back_paginations;

            event_cache_inner.back_pagination_queue.get_or_init(|| {
                BackPaginationQueue::new(
                    Arc::downgrade(event_cache_inner),
                    max_concurrent,
                    task_monitor,
                )
            });
        } else {
            trace!("back-pagination queue is disabled");
        }

        Self {
            ignore_user_list_update_task,
            auto_shrink_linked_chunk_task,
            // It is initialised with `EventCache::initialise_redecryptor`. See
            // this method to learn more.
            #[cfg(feature = "e2e-encryption")]
            redecryptor: OnceLock::new(),
            thread_subscriber_task,
            #[cfg(feature = "experimental-search")]
            search_indexing_task,
            is_shut_down: AtomicBool::new(false),
        }
    }

    /// Abort all the tasks, and prevent new ones from being spawned.
    fn abort_all(&self) {
        self.is_shut_down.store(true, Ordering::SeqCst);

        self.ignore_user_list_update_task.abort();
        self.auto_shrink_linked_chunk_task.abort();
        self.thread_subscriber_task.abort();

        #[cfg(feature = "experimental-search")]
        self.search_indexing_task.abort();

        #[cfg(feature = "e2e-encryption")]
        if let Some(redecryptor) = self.redecryptor.get() {
            redecryptor.abort();
        }
    }
}

impl fmt::Debug for EventCacheDropHandles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventCacheDropHandles").finish_non_exhaustive()
    }
}

/// An event cache, providing lots of useful functionality for clients.
///
/// Cloning is shallow, and thus is cheap to do.
///
/// See also the module-level comment.
#[derive(Clone)]
pub struct EventCache {
    /// Reference to the inner cache.
    //
    // It's behind an `Arc` to provide a cheap clone.
    inner: Arc<EventCacheInner>,

    /// Handles to keep alive the tasks listening to updates.
    //
    // It's behind an `Arc` because this value is cloned and returned to callers
    // of some methods.
    drop_handles: Arc<EventCacheDropHandles>,
}

impl fmt::Debug for EventCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventCache").finish_non_exhaustive()
    }
}

impl EventCache {
    /// Create a new [`EventCache`] for the given client.
    pub(crate) fn new(
        client: &Arc<ClientInner>,
        event_cache_store: EventCacheStoreLock,
        enable_automatic_back_pagination: bool,
    ) -> Self {
        let (generic_update_sender, _) = channel(128);
        #[cfg(feature = "experimental-search")]
        let (search_index_sender, search_index_receiver) = mpsc::unbounded_channel();
        let weak_client = WeakClient::from_inner(client);
        let linked_chunk_update_sender = LinkedChunkUpdateSender::new(
            #[cfg(feature = "experimental-search")]
            search_index_sender,
            #[cfg(feature = "experimental-search")]
            weak_client.clone(),
        );

        let client =
            weak_client.get().expect("Unreachable: `client` is still alive, it can be upgraded");

        let (auto_shrink_sender, auto_shrink_receiver) = mpsc::channel(32);

        let (thread_subscriber_sender, _thread_subscriber_receiver) = channel(128);

        #[cfg(feature = "e2e-encryption")]
        let redecryption_channels = redecryptor::RedecryptorChannels::new();

        let inner = Arc::new(EventCacheInner {
            client: weak_client,
            config: StdRwLock::new(EventCacheConfig::default()),
            state: StateLock::new(event_cache_store),
            by_room: Default::default(),
            auto_shrink_sender,
            generic_update_sender,
            linked_chunk_update_sender,
            #[cfg(feature = "e2e-encryption")]
            redecryption_channels,
            enable_automatic_back_pagination,
            back_pagination_queue: OnceLock::new(),
            thread_subscriber_sender,
        });

        let drop_handles = Arc::new(EventCacheDropHandles::new(
            &inner,
            inner.config.read().unwrap(),
            auto_shrink_receiver,
            #[cfg(feature = "experimental-search")]
            search_index_receiver,
            client,
        ));

        Self { inner, drop_handles }
    }

    /// Get a read-only handle to the global configuration of the
    /// [`EventCache`].
    pub fn config(&self) -> RwLockReadGuard<'_, EventCacheConfig> {
        self.inner.config.read().unwrap()
    }

    /// Get a writable handle to the global configuration of the [`EventCache`].
    pub fn config_mut(&self) -> RwLockWriteGuard<'_, EventCacheConfig> {
        self.inner.config.write().unwrap()
    }

    /// Initialise `Redecryptor`, aka R2D2.
    ///
    /// The `EventCache` is built when the `Client` is built. When a `Client` is
    /// built, the `OlmMachine` does not exist. Thus, `Redecryptor` will fail to
    /// start because it needs an `OlmMachine`. That's why this method exists:
    /// once the `OlmMachine` is created, this method is called to build
    /// `Redecryptor`. This usually happens in [`Client::activate`].
    ///
    /// This method initialises `Redecryptor` only once. Calling it several
    /// times will have no effect.
    ///
    /// It returns an error if the `Client` has been dropped.
    #[cfg(feature = "e2e-encryption")]
    pub(crate) fn initialise_redecryptor(&self) -> Result<()> {
        if self.drop_handles.is_shut_down.load(Ordering::SeqCst) {
            tracing::debug!("The event cache has been shut down, not starting the redecryptor");
            return Ok(());
        }

        let client = self.inner.client()?;
        let receiver =
            self.inner.redecryption_channels.decryption_request_receiver.lock().take().expect(
                "We should have initialized the channel an subscribing should happen only once",
            );

        self.drop_handles.redecryptor.get_or_init(|| {
            redecryptor::Redecryptor::new(
                &client,
                Arc::downgrade(&self.inner),
                receiver,
                &self.inner.linked_chunk_update_sender,
            )
        });

        Ok(())
    }

    /// Stop all the background work of the event cache, for good.
    ///
    /// This is meant to be called once the session has ended, e.g. after a
    /// logout: the automatic back-paginations, the redecryption of UTDs, the
    /// search indexing and the other background tasks would otherwise keep
    /// running, and keep the [`Client`] alive, for a session that can't make
    /// any request anymore.
    ///
    /// The event cache can still be read, but nothing will update it in the
    /// background anymore.
    pub(crate) fn shut_down(&self) {
        info!("Shutting down the event cache");

        if let Some(back_pagination_queue) = self.inner.back_pagination_queue.get() {
            back_pagination_queue.shut_down();
        }

        self.drop_handles.abort_all();
    }

    /// Subscribes to updates that a thread subscription has been sent.
    ///
    /// For testing purposes only.
    #[cfg(feature = "testing")]
    pub fn subscribe_thread_subscriber_updates(&self) -> Receiver<()> {
        self.inner.thread_subscriber_sender.subscribe()
    }

    /// Handle [`RoomUpdates`], i.e. the entry point of the `EventCache` for
    /// receiving new updates.
    ///
    /// This method is `pub` because the `testing` feature is turned on.
    #[cfg(feature = "testing")]
    pub async fn handle_room_updates(&self, updates: RoomUpdates) -> Result<()> {
        self.inner.handle_room_updates(updates).await
    }

    /// Handle [`RoomUpdates`], i.e. the entry point of the `EventCache` for
    /// receiving new updates.
    ///
    /// This method is `pub(crate)` because the `testing` feature is turned off.
    #[cfg(not(feature = "testing"))]
    pub(crate) async fn handle_room_updates(&self, updates: RoomUpdates) -> Result<()> {
        self.inner.handle_room_updates(updates).await
    }

    /// Return a room-specific view over the [`EventCache`].
    pub async fn room(
        &self,
        room_id: &RoomId,
    ) -> Result<(RoomEventCache, Arc<EventCacheDropHandles>)> {
        let drop_handles = self.drop_handles.clone();

        let caches_for_room = self.inner.all_caches_for_room(room_id).await?;

        Ok((caches_for_room.room().clone(), drop_handles))
    }

    /// Return a thread-specific view over the [`EventCache`].
    ///
    /// Note: it is impossible to know if `thread_id` represents a valid thread
    /// identifier. It means it's possible to create a [`ThreadEventCache`] for
    /// an event that is not a thread root.
    pub async fn thread(
        &self,
        room_id: &RoomId,
        thread_id: &EventId,
    ) -> Result<(ThreadEventCache, Arc<EventCacheDropHandles>)> {
        let drop_handles = self.drop_handles.clone();

        let caches_for_room = self.inner.all_caches_for_room(room_id).await?;

        Ok((caches_for_room.thread(thread_id.to_owned()).await?.deref().clone(), drop_handles))
    }

    /// Return a pinned-events-specific view over the [`EventCache`].
    pub async fn pinned_events(
        &self,
        room_id: &RoomId,
    ) -> Result<(PinnedEventsCache, Arc<EventCacheDropHandles>)> {
        let drop_handles = self.drop_handles.clone();

        let caches_for_room = self.inner.all_caches_for_room(room_id).await?;

        Ok((caches_for_room.pinned_events().await?.clone(), drop_handles))
    }

    /// Return an event-focused view over the [`EventCache`].
    pub async fn event_focused(
        &self,
        room_id: &RoomId,
        event_id: &EventId,
        thread_mode: EventFocusThreadMode,
        number_of_initial_events: u16,
    ) -> Result<(EventFocusedCache, Arc<EventCacheDropHandles>)> {
        let drop_handles = self.drop_handles.clone();

        let caches_for_room = self.inner.all_caches_for_room(room_id).await?;

        Ok((
            caches_for_room
                .event_focused(event_id.to_owned(), thread_mode, number_of_initial_events)
                .await?
                .deref()
                .clone(),
            drop_handles,
        ))
    }

    /// Get the [`ThreadInfo`] of a thread, if any.
    pub async fn thread_info(
        &self,
        room_id: &RoomId,
        thread_id: &EventId,
    ) -> Result<Option<ThreadInfo>> {
        let Some(client) = self.inner.client.get() else {
            return Ok(None);
        };

        // We can go directly on the store. I don't think we need to go through
        // the `State`, as the data cannot be outdated/dirty: the store
        // is the source of truth.
        let store = match client.event_cache_store().lock().await? {
            MappedCrossProcessLockState::Clean(store)
            | MappedCrossProcessLockState::Dirty(store) => store,
        };

        Ok(store.load_thread_info(room_id, thread_id, false).await?)
    }

    /// Forget all caches related to a single room.
    ///
    /// This will notify any live observers that the room has been cleared.
    pub async fn forget_room(&self, room_id: &RoomId) -> Result<()> {
        self.inner.forget_room(room_id).await
    }

    /// All the events of a room that are saved in the store.
    #[cfg(any(feature = "experimental-search", feature = "post-quantum"))]
    pub async fn stored_events(
        &self,
        room_id: &RoomId,
    ) -> Result<Vec<matrix_sdk_base::event_cache::Event>> {
        self.inner.all_caches_for_room(room_id).await?.stored_events().await
    }

    /// Not part of the upstream SDK: the saved events of a room with this type.
    pub async fn stored_events_of_type(
        &self,
        room_id: &RoomId,
        event_type: &str,
    ) -> Result<Vec<matrix_sdk_base::event_cache::Event>> {
        self.inner.all_caches_for_room(room_id).await?.stored_events_of_type(event_type).await
    }

    /// Not part of the upstream SDK: the saved events of a room that need this
    /// room key.
    pub async fn stored_events_of_session(
        &self,
        room_id: &RoomId,
        session_id: &str,
    ) -> Result<Vec<matrix_sdk_base::event_cache::Event>> {
        self.inner.all_caches_for_room(room_id).await?.stored_events_of_session(session_id).await
    }

    /// Not part of the upstream SDK: whether something may be missing between
    /// the start of a room and the newest event of it that is saved.
    pub async fn has_gaps(&self, room_id: &RoomId) -> Result<bool> {
        if self.saved_without_a_gap(room_id, false).await? {
            return Ok(false);
        }
        self.inner.all_caches_for_room(room_id).await?.has_gaps().await
    }

    /// Not part of the upstream SDK: the newest saved events of a room, in their
    /// order and back to the first gap between them, and about as many as asked for.
    /// Only those that were opened count for that.
    pub async fn newest_events(
        &self,
        room_id: &RoomId,
        about: usize,
    ) -> Result<Vec<matrix_sdk_base::event_cache::Event>> {
        self.inner.all_caches_for_room(room_id).await?.newest_events(about).await
    }

    /// Not part of the upstream SDK: ask for what is missing between the saved
    /// events of a room, if the app was closed before it all came. Returns
    /// whether something is missing.
    pub async fn fill_gaps(&self, room_id: &RoomId) -> Result<bool> {
        if self.saved_without_a_gap(room_id, true).await? {
            return Ok(false);
        }
        let caches = self.inner.all_caches_for_room(room_id).await?;
        let Some(event_id) = caches.last_before_oldest_gap().await? else { return Ok(false) };
        if let Some(queue) = self.back_pagination_queue() {
            queue.fill_gap(room_id, &event_id);
        }
        Ok(true)
    }

    /// Not part of the upstream SDK: a server may look only at the newest events
    /// of a room when it makes an answer. If all of those are from people whom
    /// the user ignores, Synapse leaves the room out, and what the others wrote
    /// before them is never told. That happens when much came at once, so this is
    /// for the first moments after a break.
    pub(crate) async fn look_behind_ignored_users(&self) {
        let Some(client) = self.inner.client.get() else { return };
        let ignored = client.base_client().get_ignore_user_list().await.unwrap_or_default();
        if ignored.is_empty() {
            return;
        }
        for room in client.joined_rooms() {
            let mut is_there = false;
            for user in &ignored {
                is_there |= matches!(room.get_member_no_sync(user).await, Ok(Some(_)));
            }
            if !is_there {
                continue;
            }
            if let Err(error) = self.look_behind(&room, &ignored).await {
                warn!(room_id = ?room.room_id(), "Couldn't ask what was left out: {error}");
            }
        }
    }

    async fn look_behind(
        &self,
        room: &Room,
        ignored: &[OwnedUserId],
    ) -> std::result::Result<(), crate::Error> {
        #[cfg(feature = "post-quantum")]
        let client = room.client();
        let mut options = MessagesOptions::backward();
        options.limit = uint!(30);
        options.filter.not_senders = ignored.to_vec();
        let newest = room.messages(options).await?;
        let mut events = newest.chunk;
        events.reverse();
        // Some are never saved, and would count as left out each time.
        #[cfg(feature = "post-quantum")]
        let fit: std::collections::BTreeSet<OwnedEventId> = {
            let store = match client.event_cache_store().lock().await? {
                MappedCrossProcessLockState::Clean(store)
                | MappedCrossProcessLockState::Dirty(store) => store,
            };
            let fit = known_events::keep_known_events(room, &store, events.clone()).await?;
            fit.iter().filter_map(|event| event.event_id().map(ToOwned::to_owned)).collect()
        };
        #[cfg(feature = "post-quantum")]
        events.retain(|event| event.event_id().is_some_and(|event_id| fit.contains(event_id)));
        let (cache, _keep) = self.room(room.room_id()).await?;
        let mut known = Vec::new();
        for event in &events {
            let Some(event_id) = event.event_id() else { continue };
            known.push(cache.find_event(event_id).await?.is_some());
        }
        let first_known = known.iter().position(|known| *known);
        let missing = first_known
            .and_then(|at| known[at..].iter().position(|known| !known).map(|missing| at + missing));
        let timeline = match missing {
            // One that is known stands before it, so these are all. Those before it stay where they are.
            Some(missing) => {
                Timeline { limited: false, prev_batch: None, events: events.split_off(missing) }
            }
            None if first_known == Some(0) || events.is_empty() => return Ok(()),
            // Only the start of what is saved here, and it's known that there is more before it.
            None if let Some(at) = first_known
                && let Some(first) = events[at].event_id()
                && self.stands_behind_a_gap(room.room_id(), first).await? =>
            {
                return Ok(());
            }
            // Still older ones can be missing as well.
            None => Timeline { limited: true, prev_batch: newest.end, events },
        };
        // The news of it came meanwhile.
        if let Some(first) = timeline.events.first().and_then(|event| event.event_id())
            && cache.find_event(first).await?.is_some()
        {
            return Ok(());
        }
        info!(room_id = ?room.room_id(), "The server left out what others wrote");
        // As if it had told them itself.
        let update = JoinedRoomUpdate { timeline, ..Default::default() };
        let mut updates = RoomUpdates::default();
        updates.joined.insert(room.room_id().to_owned(), update);
        self.inner.handle_room_updates(updates).await?;
        Ok(())
    }

    /// Whether it's known that something is missing right before this event.
    async fn stands_behind_a_gap(&self, room_id: &RoomId, event_id: &EventId) -> Result<bool> {
        use matrix_sdk_base::{
            event_cache::{Event, Gap},
            linked_chunk::{ChunkContent, LinkedChunkId, RawChunk},
        };
        let Some(client) = self.inner.client.get() else { return Ok(false) };
        let store = match client.event_cache_store().lock().await? {
            MappedCrossProcessLockState::Clean(store)
            | MappedCrossProcessLockState::Dirty(store) => store,
        };
        let chunks = store.load_all_chunks(LinkedChunkId::Room(room_id)).await?;
        let first = |chunk: &RawChunk<Event, Gap>| match &chunk.content {
            ChunkContent::Items(items) => {
                items.first().and_then(|one| one.event_id().map(ToOwned::to_owned))
            }
            ChunkContent::Gap(_) => None,
        };
        let Some(chunk) = chunks.iter().find(|chunk| first(chunk).as_deref() == Some(event_id))
        else {
            return Ok(false);
        };
        let before = chunks.iter().find(|one| Some(one.identifier) == chunk.previous);
        Ok(before.is_some_and(|one| matches!(one.content, ChunkContent::Gap(_))))
    }

    /// What the store alone can say. The caches of a room keep its newest events
    /// in memory from then on, and with hundreds of rooms that's a lot for a
    /// phone, only to hear that nothing is missing.
    async fn saved_without_a_gap(&self, room_id: &RoomId, the_start_too: bool) -> Result<bool> {
        let Some(client) = self.inner.client.get() else { return Ok(false) };
        let store = match client.event_cache_store().lock().await? {
            MappedCrossProcessLockState::Clean(store)
            | MappedCrossProcessLockState::Dirty(store) => store,
        };
        let id = matrix_sdk_base::linked_chunk::LinkedChunkId::Room(room_id);
        let chunks = store.load_all_chunks_metadata(id).await?;
        // What is missing before the first event isn't between any.
        let may_stay = |first: bool| the_start_too && first;
        Ok(chunks.iter().any(|chunk| chunk.num_items > 0)
            && chunks.iter().all(|chunk| chunk.num_items > 0 || may_stay(chunk.previous.is_none())))
    }

    /// Not part of the upstream SDK: ask for a part of what was said in a room
    /// before the first event that is saved. The server doesn't keep it for ever,
    /// so a new device can't wait until somebody scrolls there.
    pub async fn fetch_history(&self, room_id: &RoomId) -> Result<History> {
        if !self.has_gaps(room_id).await? {
            return Ok(History::Complete);
        }
        Ok(match self.back_pagination_queue() {
            Some(queue) => queue.fetch_history(room_id).await,
            None => History::Complete,
        })
    }

    /// Not part of the upstream SDK: every event that gets into the store or
    /// changes there, wherever it comes from: a sync, older history, or a room
    /// key that arrived after its message. Redactions are among them, and what
    /// they redacted often follows in its new form.
    #[cfg(feature = "experimental-search")]
    pub fn subscribe_to_stored_events(
        &self,
    ) -> Receiver<(OwnedRoomId, Vec<matrix_sdk_base::event_cache::Event>)> {
        self.inner.linked_chunk_update_sender.subscribe_to_stored_events()
    }

    /// Not part of the upstream SDK: whoever got a batch of events from
    /// [`Self::subscribe_to_stored_events`] has done what follows from them.
    #[cfg(feature = "experimental-search")]
    pub async fn has_seen_stored_events(&self, room_id: &RoomId) {
        self.inner.linked_chunk_update_sender.has_seen(room_id).await
    }

    /// Not part of the upstream SDK: the rooms with events that nobody had seen
    /// yet when the process ended the last time. To be asked once, after
    /// subscribing. Each of them needs [`Self::has_seen_stored_events`] too.
    ///
    /// Where it's known which events these are, they come like news to whoever
    /// subscribed, and the room isn't named here.
    #[cfg(feature = "experimental-search")]
    pub async fn rooms_with_unseen_events(&self) -> Vec<OwnedRoomId> {
        let sender = &self.inner.linked_chunk_update_sender;
        let mut all_of = Vec::new();
        for (room_id, events) in sender.unseen_from_before().await {
            match self.find_those(&room_id, events).await {
                Some(events) if events.is_empty() => sender.stored_nothing(&room_id).await,
                Some(events) => sender.send_to_search_index(room_id, events),
                None => {
                    sender.index_all_of(room_id.clone());
                    all_of.push(room_id);
                }
            }
        }
        all_of
    }

    #[cfg(feature = "experimental-search")]
    async fn find_those(
        &self,
        room_id: &RoomId,
        ids: Option<Vec<ruma::OwnedEventId>>,
    ) -> Option<Vec<matrix_sdk_base::event_cache::Event>> {
        let (room_cache, _drop_handles) = self.room(room_id).await.ok()?;
        let mut events = Vec::new();
        for id in ids? {
            // One that isn't there was never stored.
            events.extend(room_cache.find_event(&id).await.ok()?);
        }
        Some(events)
    }

    /// Not part of the upstream SDK: the rooms with events that whoever subscribed
    /// isn't done with, and how many batches of each. For when they couldn't keep
    /// up. To be asked after subscribing once more.
    #[cfg(feature = "experimental-search")]
    pub async fn rooms_not_seen_yet(&self) -> Vec<(OwnedRoomId, usize)> {
        self.inner.linked_chunk_update_sender.not_seen_yet().await
    }

    /// Not part of the upstream SDK: all that [`Self::rooms_not_seen_yet`] said of
    /// this room has been looked at.
    #[cfg(feature = "experimental-search")]
    pub async fn has_seen_batches(&self, room_id: &RoomId, batches: usize) {
        self.inner.linked_chunk_update_sender.has_seen_all(room_id, batches).await
    }

    /// Not part of the upstream SDK: whether a search can miss something that is
    /// stored already.
    #[cfg(feature = "experimental-search")]
    pub async fn is_search_behind(&self) -> bool {
        self.inner.linked_chunk_update_sender.is_index_behind().await
    }

    /// Not part of the upstream SDK: open what a search in these rooms needs, all
    /// at once.
    #[cfg(feature = "experimental-search")]
    pub async fn open_search_of(&self, rooms: Vec<OwnedRoomId>) {
        if let Ok(client) = self.inner.client() {
            client.search_index().open_indexes(rooms.into_iter()).await;
        }
    }

    /// Not part of the upstream SDK: nobody searches any more. In years the
    /// indexes of all rooms are a hundred megabytes, and a message that closes
    /// them may not come for hours. The next search opens them again.
    #[cfg(feature = "experimental-search")]
    pub async fn close_search(&self) {
        if let Ok(client) = self.inner.client() {
            client.search_index().close_now_and_then(std::time::Duration::ZERO).await;
        }
    }

    /// Not part of the upstream SDK: words are cut in another way now than when
    /// these rooms were indexed. Once, all that is stored of them is indexed again.
    #[cfg(feature = "experimental-search")]
    pub async fn renew_search_of(&self, rooms: Vec<OwnedRoomId>) {
        let Ok(client) = self.inner.client() else { return };
        let Some(dir) = client.search_index().directory() else { return };
        let marker = dir.join(crate::search_index::REINDEX_MARKER);
        if marker.exists() {
            return;
        }
        self.inner.linked_chunk_update_sender.index_again(rooms).await;
        // What is left to do is noted by now.
        if let Err(error) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(marker, b"")) {
            tracing::warn!("couldn't write the reindex marker: {error}");
        }
    }

    /// Cleanly clear all the rooms' event caches.
    ///
    /// This will notify any live observers that the room has been cleared.
    pub async fn clear_all_rooms(&self) -> Result<()> {
        self.inner.clear_all_rooms().await
    }

    /// Subscribe to room _generic_ updates.
    ///
    /// If one wants to listen what has changed in a specific room for example,
    /// the [`RoomEventCache::subscribe`] is recommended. However, the
    /// [`Subscriber`] type triggers side-effects.
    ///
    /// If one wants to get a high-overview, generic, updates for rooms, and
    /// without side-effects, this method is recommended. Also, dropping the
    /// receiver of this channel will not trigger any side-effect.
    pub fn subscribe_to_room_generic_updates(&self) -> Receiver<RoomEventCacheGenericUpdate> {
        self.inner.generic_update_sender.subscribe()
    }

    /// Returns the shared [`BackPaginationQueue`], if enabled at construction
    /// with [`ClientBuilder::with_enable_automatic_back_pagination`].
    ///
    /// [`ClientBuilder::with_enable_automatic_back_pagination`]: crate::ClientBuilder::with_enable_automatic_back_pagination
    pub fn back_pagination_queue(&self) -> Option<BackPaginationQueue> {
        self.inner.back_pagination_queue.get().cloned()
    }
}

/// Global configuration for the [`EventCache`], applied to every single room.
#[derive(Clone, Copy, Debug)]
pub struct EventCacheConfig {
    /// Maximum number of concurrent /event requests when loading pinned events.
    pub max_pinned_events_concurrent_requests: usize,

    /// Maximum number of pinned events to load, for any room.
    pub max_pinned_events_to_load: usize,

    /// The maximum number of back-paginations the background queue runs at
    /// once, across all rooms and use cases. Bounds server load.
    ///
    /// Defaults to
    /// [`EventCacheConfig::DEFAULT_MAX_CONCURRENT_BACK_PAGINATIONS`].
    pub max_concurrent_back_paginations: NonZeroUsize,
}

impl EventCacheConfig {
    /// The default maximum number of pinned events to load.
    pub const DEFAULT_MAX_EVENTS_TO_LOAD: usize = 128;

    /// The default maximum number of concurrent requests to perform when
    /// loading the pinned events.
    pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 8;

    /// The default maximum number of concurrent background back-paginations
    /// (see also [`EventCacheConfig::max_concurrent_back_paginations`]).
    pub const DEFAULT_MAX_CONCURRENT_BACK_PAGINATIONS: NonZeroUsize = NonZeroUsize::new(3).unwrap();
}

impl Default for EventCacheConfig {
    fn default() -> Self {
        Self {
            max_pinned_events_concurrent_requests: Self::DEFAULT_MAX_CONCURRENT_REQUESTS,
            max_pinned_events_to_load: Self::DEFAULT_MAX_EVENTS_TO_LOAD,
            max_concurrent_back_paginations: Self::DEFAULT_MAX_CONCURRENT_BACK_PAGINATIONS,
        }
    }
}

type CachesByRoom = HashMap<OwnedRoomId, Caches>;

struct EventCacheInner {
    /// A weak reference to the inner client, useful when trying to get a handle
    /// on the owning client.
    client: WeakClient,

    /// Global configuration for the event cache.
    config: StdRwLock<EventCacheConfig>,

    /// Lock around the state of the Event Cache, containing all the cache
    /// states.
    state: StateLock,

    /// Lazily-filled cache of live [`RoomEventCache`], once per room.
    //
    // It's behind an `Arc` to get owned locks.
    by_room: Arc<RwLock<CachesByRoom>>,

    /// A sender for notifications that a room _may_ need to be auto-shrunk.
    ///
    /// Needs to live here, so it may be passed to each [`RoomEventCache`]
    /// instance.
    ///
    /// See doc comment of [`tasks::auto_shrink_linked_chunk_task`].
    auto_shrink_sender: mpsc::Sender<AutoShrinkMessage>,

    /// A sender for room generic update.
    ///
    /// See doc comment of [`RoomEventCacheGenericUpdate`] and
    /// [`EventCache::subscribe_to_room_generic_updates`].
    generic_update_sender: Sender<RoomEventCacheGenericUpdate>,

    /// A sender for a persisted linked chunk update.
    ///
    /// This is used to notify that some linked chunk has persisted some updates
    /// to a store, during sync or a back-pagination of _any_ linked chunk. This
    /// can be used by observers to look for new events.
    ///
    /// See doc comment of [`RoomEventCacheLinkedChunkUpdate`].
    linked_chunk_update_sender: LinkedChunkUpdateSender,

    /// A test helper receiver that will be emitted every time the thread
    /// subscriber task subscribed to a new thread.
    ///
    /// This is helpful for tests to coordinate that a new thread subscription
    /// has been sent or not.
    thread_subscriber_sender: Sender<()>,

    #[cfg(feature = "e2e-encryption")]
    redecryption_channels: redecryptor::RedecryptorChannels,

    /// Whether to spawn the [`BackPaginationQueue`] at subscription time; set
    /// once, at construction, via
    /// [`ClientBuilder::with_enable_automatic_back_pagination`].
    ///
    /// [`ClientBuilder::with_enable_automatic_back_pagination`]: crate::ClientBuilder::with_enable_automatic_back_pagination
    enable_automatic_back_pagination: bool,

    /// State for the automatic pagination mechanism.
    ///
    /// Deferred initialization: spawned at subscription time, if
    /// `enable_automatic_back_pagination` is set.
    back_pagination_queue: OnceLock<BackPaginationQueue>,
}

/// Whether the same thing can go well a moment later. What is damaged or can't
/// be read stays like that.
fn can_go_well_later(error: &EventCacheError) -> bool {
    error.can_go_well_later()
}

impl EventCacheError {
    /// Not part of the upstream SDK: whether the same thing can go well a
    /// moment later. What is damaged stays like that.
    pub fn can_go_well_later(&self) -> bool {
        !matches!(
            self,
            EventCacheError::RoomNotFound { .. }
                | EventCacheError::LinkedChunkLoader(_)
                | EventCacheError::Storage(
                    EventCacheStoreError::InvalidData { .. }
                        | EventCacheStoreError::Encryption(_)
                        | EventCacheStoreError::Codec(_)
                        | EventCacheStoreError::Serialization(_)
                )
        )
    }
}

impl EventCacheInner {
    fn client(&self) -> Result<Client> {
        self.client.get().ok_or(EventCacheError::ClientDropped)
    }

    /// Clear a single room's data.
    async fn forget_room(&self, room_id: &RoomId) -> Result<()> {
        // The constraints are very similar to what we do in `clear_all_rooms`.
        // See this information to understand them.

        let mut caches_for_all_rooms = self.by_room.write().await;

        // Clear the room's stored events and remove its underlying state
        self.state.clear_and_remove(&caches_for_all_rooms, room_id).await?;

        // Finally, we forget the corresponding caches.
        caches_for_all_rooms.remove(room_id);

        Ok(())
    }

    /// Clears all the rooms' data.
    async fn clear_all_rooms(&self) -> Result<()> {
        // Okay, here's where things get delicate.
        //
        // On the one hand, `by_room` may include storage for _some_ caches that
        // we know about, but not _all_ of them. Any cache that hasn't been
        // loaded in the client, or touched by a sync, will remain unloaded in
        // memory, so it will be missing from `self.by_room`. As a result, we
        // need to make sure that we're hitting the storage backend to _really_
        // clear all the caches, including those that haven't been loaded yet.
        //
        // On the other hand, one must NOT clear the `by_room` map, because if
        // someone subscribed to a cache update, they would never get any new
        // update for that cache, since re-creating the cache would create a
        // new, unrelated sender.
        //
        // So we need to _keep_ the caches in `by_room` alive, while clearing
        // them in the store backend.
        //
        // As a result, for a short while, the in-memory linked chunks will be
        // desynchronised from the storage. We need to be careful then. During
        // that short while, we don't want _anyone_ to touch the linked chunks
        // (be it in memory or in the storage).
        //
        // And since that requirement applies to _any_ cache in `by_room` at the
        // same time, we'll have to take the lock for _all_ the live caches and
        // for the states, so as to properly clear the underlying storage.

        // We acquire an exclusive access to `by_room`.
        let caches_for_all_rooms = self.by_room.write().await;

        // Then, we can clear and reload the states for all the rooms.
        self.state.clear_and_reload(&caches_for_all_rooms, None).await?;

        Ok(())
    }

    /// Handles a single set of room updates at once.
    #[instrument(skip(self, updates))]
    async fn handle_room_updates(&self, updates: RoomUpdates) -> Result<()> {
        // NOTE: We tried to make this concurrent at some point, but it turned
        // out to be a performance regression, even for large sync updates.
        // Lacking time to investigate, this code remains sequential for now.
        // See also https://github.com/matrix-org/matrix-rust-sdk/pull/5426.

        // Not part of the upstream SDK: what goes wrong in one room doesn't keep
        // the others from their news. If it can go well the next time, like on a
        // disk that is full for a moment, the answer counts as not received, so
        // that the server sends it again. If it can't, because what is stored of
        // the room is damaged, nothing would ever arrive any more.
        let mut to_try_again = None;
        let keep_going = |room_id: &RoomId, handled: Result<()>, to_try_again: &mut Option<_>| {
            let Err(error) = handled else { return };
            error!(?room_id, "Couldn't take in what is new in a room: {error}");
            if can_go_well_later(&error) {
                to_try_again.get_or_insert(error);
            }
        };

        // Left rooms.
        for (room_id, left_room_update) in updates.left {
            trace!(?room_id, "Handling a `LeftRoomUpdate`");

            let handled = match self.caches_if_known(&room_id).await {
                Ok(Some(caches)) => caches.handle_left_room_update(left_room_update).await,
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            keep_going(&room_id, handled, &mut to_try_again);
        }

        // Joined rooms.
        for (room_id, joined_room_update) in updates.joined {
            trace!(?room_id, "Handling a `JoinedRoomUpdate`");

            let handled = match self.caches_if_known(&room_id).await {
                Ok(Some(caches)) => caches.handle_joined_room_update(joined_room_update).await,
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            keep_going(&room_id, handled, &mut to_try_again);
        }

        // Invited rooms.
        //
        // We don't handle `updates.invite` because they contain stripped-state
        // events, which is not handled by the Event Cache for the moment.

        to_try_again.map_or(Ok(()), Err)
    }

    /// Not part of the upstream SDK: the caches of a room, or nothing if the
    /// client doesn't know the room.
    ///
    /// The server can still have something to say about a room that was
    /// forgotten here, like who has read what. With an error the answer would
    /// count as not received, the server would send the same one again, and
    /// nothing would arrive any more.
    async fn caches_if_known(
        &self,
        room_id: &RoomId,
    ) -> Result<Option<OwnedRwLockReadGuard<CachesByRoom, Caches>>> {
        match self.all_caches_for_room(room_id).await {
            Ok(caches) => Ok(Some(caches)),
            Err(EventCacheError::RoomNotFound { .. }) => {
                debug!(?room_id, "Got something for a room that nobody knows");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Return all the event caches associated to a specific room.
    async fn all_caches_for_room(
        &self,
        room_id: &RoomId,
    ) -> Result<OwnedRwLockReadGuard<CachesByRoom, Caches>> {
        // Fast path: the entry exists; let's acquire a read lock, it's cheaper
        // than a write lock.
        match OwnedRwLockReadGuard::try_map(self.by_room.clone().read_owned().await, |by_room| {
            by_room.get(room_id)
        }) {
            Ok(caches) => Ok(caches),

            Err(by_room_guard) => {
                // Slow-path: the entry doesn't exist; let's acquire a write
                // lock.
                drop(by_room_guard);
                let by_room_guard = self.by_room.clone().write_owned().await;

                // In the meanwhile, some other caller might have obtained write
                // access and done the same, so check for existence again.
                let mut by_room_guard =
                    match OwnedRwLockWriteGuard::try_downgrade_map(by_room_guard, |by_room| {
                        by_room.get(room_id)
                    }) {
                        Ok(caches) => return Ok(caches),
                        Err(by_room_guard) => by_room_guard,
                    };

                let caches = Caches::new(
                    &self.client,
                    room_id,
                    self.generic_update_sender.clone(),
                    self.linked_chunk_update_sender.clone(),
                    self.auto_shrink_sender.clone(),
                    &self.state,
                    self.back_pagination_queue.get().cloned(),
                )
                .await?;

                by_room_guard.insert(room_id.to_owned(), caches);

                Ok(OwnedRwLockWriteGuard::try_downgrade_map(by_room_guard, |by_room| {
                    by_room.get(room_id)
                })
                .expect("`Caches` has just been inserted"))
            }
        }
    }
}

/// Indicate where events are coming from.
#[derive(Debug, Clone)]
pub enum EventsOrigin {
    /// Events are coming from a sync.
    Sync,

    /// Events are coming from pagination.
    Pagination,

    /// The cause of the change is purely internal to the cache.
    Cache,
}

#[cfg(test)]
mod tests {
    use std::{ops::Not, sync::Arc, time::Duration};

    use assert_matches::assert_matches;
    use futures_util::FutureExt as _;
    use matrix_sdk_base::{
        RoomState,
        cross_process_lock::CrossProcessLockConfig,
        event_cache::store::{EventCacheStore, MemoryStore},
        linked_chunk::{ChunkIdentifier, LinkedChunkId, Position, Update},
        store::StoreConfig,
        sync::{JoinedRoomUpdate, RoomUpdates, Timeline},
    };
    use matrix_sdk_test::{
        JoinedRoomBuilder, SyncResponseBuilder, TestRoom, User, async_test,
        event_factory::EventFactory,
    };
    use ruma::{event_id, room_id};
    use tokio::time::sleep;

    use super::{EventCacheError, RoomEventCacheGenericUpdate};
    use crate::test_utils::{assert_event_matches_msg, client::MockClientBuilder};

    /// Not part of the upstream SDK: a room was forgotten here, and the server
    /// still says who types in it. The news of the other rooms count.
    #[async_test]
    async fn test_news_of_a_forgotten_room_are_no_error() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = room_id!("!here:localhost");
        client.base_client().get_or_create_room(room_id, matrix_sdk_base::RoomState::Joined);
        let event_cache = client.event_cache().unwrap();

        let f = EventFactory::new().room(room_id).sender(ruma::user_id!("@a:localhost"));
        let mut updates = RoomUpdates::default();
        updates.joined.insert(room_id!("!gone:localhost").to_owned(), JoinedRoomUpdate::default());
        updates.left.insert(room_id!("!left:localhost").to_owned(), Default::default());
        updates.joined.insert(
            room_id.to_owned(),
            JoinedRoomUpdate {
                timeline: Timeline {
                    events: vec![f.text_msg("still here").event_id(event_id!("$1")).into_event()],
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        event_cache.handle_room_updates(updates).await.unwrap();
        assert_eq!(event_cache.stored_events(room_id).await.unwrap().len(), 1);
    }

    #[cfg(not(target_family = "wasm"))]
    #[async_test]
    async fn test_logout_shuts_down_the_event_cache() {
        use std::ops::ControlFlow;

        use matrix_sdk_common::timeout::timeout;

        use super::back_pagination_queue::{
            BackPaginationLimit, BackPaginationQueueError, BackPaginationRequest, Priority,
        };
        use crate::test_utils::mocks::MatrixMockServer;

        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;

        server.mock_logout().ok().mock_once().mount().await;

        let event_cache = client.event_cache().unwrap();
        let back_pagination_queue = event_cache
            .back_pagination_queue()
            .expect("the back-pagination queue should be enabled");
        let drop_handles = event_cache.drop_handles.clone();

        assert!(drop_handles.ignore_user_list_update_task.is_finished().not());

        client.logout().await.unwrap();

        // All the background tasks are aborted…
        timeout(
            async {
                while !(drop_handles.ignore_user_list_update_task.is_finished()
                    && drop_handles.auto_shrink_linked_chunk_task.is_finished()
                    && drop_handles.thread_subscriber_task.is_finished())
                {
                    sleep(Duration::from_millis(10)).await;
                }
            },
            Duration::from_secs(5),
        )
        .await
        .expect("the event cache tasks should be aborted after a logout");

        #[cfg(feature = "experimental-search")]
        assert!(drop_handles.search_indexing_task.is_finished());

        // … and the back-pagination queue doesn't accept new requests anymore.
        timeout(
            async {
                loop {
                    let request = BackPaginationRequest {
                        room_id: TestRoom::Default.into(),
                        priority: Priority::Normal,
                        stop: Box::new(|_| ControlFlow::Continue(())),
                        batch_size: 10,
                        limit: BackPaginationLimit::Unbounded,
                        up_to: None,
                    };

                    if let Err(BackPaginationQueueError::ShutDown) =
                        back_pagination_queue.enqueue(request)
                    {
                        break;
                    }

                    sleep(Duration::from_millis(10)).await;
                }
            },
            Duration::from_secs(5),
        )
        .await
        .expect("the back-pagination queue should be shut down after a logout");
    }

    #[async_test]
    async fn test_get_event_by_id() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id1 = TestRoom::Default;
        let room_id2 = TestRoom::Other;

        client.base_client().get_or_create_room(room_id1.into(), RoomState::Joined);
        client.base_client().get_or_create_room(room_id2.into(), RoomState::Joined);

        let event_cache = client.event_cache().unwrap();

        // Insert two rooms with a few events.
        let f = EventFactory::new().room(room_id1).sender(User::Alice);

        let eid1 = event_id!("$1");
        let eid2 = event_id!("$2");
        let eid3 = event_id!("$3");

        let joined_room_update1 = JoinedRoomUpdate {
            timeline: Timeline {
                events: vec![
                    f.text_msg("hey").event_id(eid1).into(),
                    f.text_msg("you").event_id(eid2).into(),
                ],
                ..Default::default()
            },
            ..Default::default()
        };

        let joined_room_update2 = JoinedRoomUpdate {
            timeline: Timeline {
                events: vec![f.text_msg("bjr").event_id(eid3).into()],
                ..Default::default()
            },
            ..Default::default()
        };

        let mut updates = RoomUpdates::default();
        updates.joined.insert(room_id1.into(), joined_room_update1);
        updates.joined.insert(room_id2.into(), joined_room_update2);

        // Have the event cache handle them.
        event_cache.inner.handle_room_updates(updates).await.unwrap();

        // We can find the events in a single room.
        let (room_event_cache, _drop_handles) = event_cache.room(room_id1.into()).await.unwrap();

        let found1 = room_event_cache.find_event(eid1).await.unwrap().unwrap();
        assert_event_matches_msg(&found1, "hey");

        let found2 = room_event_cache.find_event(eid2).await.unwrap().unwrap();
        assert_event_matches_msg(&found2, "you");

        // Retrieving the event with id3 from the room which doesn't contain it
        // will fail…
        assert!(room_event_cache.find_event(eid3).await.unwrap().is_none());
    }

    #[async_test]
    async fn test_generic_update_when_loading_rooms() {
        // Create 2 rooms. One of them has data in the event cache storage.
        let user = User::Alice;

        let room_id_0 = TestRoom::Default;
        let room_id_1 = TestRoom::Other;

        let event_factory = EventFactory::new().room(room_id_0).sender(user);

        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id_0.into()),
                vec![
                    // Non-empty items chunk.
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(0), 0),
                        items: vec![
                            event_factory
                                .text_msg("hello")
                                .event_id(event_id!("$ev0"))
                                .into_event(),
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

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id_0.into(), RoomState::Joined);
        client.base_client().get_or_create_room(room_id_1.into(), RoomState::Joined);

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        // Room 0 has initial data, so it must trigger a generic update.
        {
            let _room_event_cache = event_cache.room(room_id_0.into()).await.unwrap();

            assert_matches!(
                generic_stream.recv().await,
                Ok(RoomEventCacheGenericUpdate { room_id }) => {
                    assert_eq!(room_id, room_id_0);
                }
            );
        }

        // Room 1 has NO initial data, so nothing should happen.
        {
            let _room_event_cache = event_cache.room(room_id_1.into()).await.unwrap();

            assert!(generic_stream.recv().now_or_never().is_none());
        }
    }

    #[async_test]
    async fn test_generic_update_when_paginating_room() {
        // Create 1 room, with 4 chunks in the event cache storage.
        let user = User::Alice;
        let room_id = TestRoom::Default;

        let event_factory = EventFactory::new().room(room_id).sender(user);

        let event_cache_store = MemoryStore::new();
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(room_id.into()),
                vec![
                    // Empty chunk.
                    Update::NewItemsChunk {
                        previous: None,
                        new: ChunkIdentifier::new(0),
                        next: None,
                    },
                    // Empty chunk.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(0)),
                        new: ChunkIdentifier::new(1),
                        next: None,
                    },
                    // Non-empty items chunk.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(1)),
                        new: ChunkIdentifier::new(2),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(2), 0),
                        items: vec![
                            event_factory
                                .text_msg("hello")
                                .event_id(event_id!("$ev0"))
                                .into_event(),
                        ],
                    },
                    // Non-empty items chunk.
                    Update::NewItemsChunk {
                        previous: Some(ChunkIdentifier::new(2)),
                        new: ChunkIdentifier::new(3),
                        next: None,
                    },
                    Update::PushItems {
                        at: Position::new(ChunkIdentifier::new(3), 0),
                        items: vec![
                            event_factory
                                .text_msg("world")
                                .event_id(event_id!("$ev1"))
                                .into_event(),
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

        let event_cache = client.event_cache().unwrap();

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        let mut generic_stream = event_cache.subscribe_to_room_generic_updates();

        // Room is initialised, it gets one event in the timeline.
        let (room_event_cache, _) = event_cache.room(room_id.into()).await.unwrap();

        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(room_id, expected_room_id);
            }
        );

        let pagination = room_event_cache.pagination();

        // Paginate, it gets one new event in the timeline.
        let pagination_outcome = pagination.run_backwards_once(1).await.unwrap();

        assert_eq!(pagination_outcome.events.len(), 1);
        assert!(pagination_outcome.reached_start.not());
        assert_matches!(
            generic_stream.recv().await,
            Ok(RoomEventCacheGenericUpdate { room_id: expected_room_id }) => {
                assert_eq!(room_id, expected_room_id);
            }
        );

        // Paginate, it goes through the empty chunks, gets zero new event in
        // the timeline, and reaches the start.
        let pagination_outcome = pagination.run_backwards_once(1).await.unwrap();

        assert!(pagination_outcome.events.is_empty());
        assert!(pagination_outcome.reached_start);
        assert!(generic_stream.recv().now_or_never().is_none());
    }

    #[async_test]
    async fn test_for_room_when_room_is_not_found() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = TestRoom::Default;

        let event_cache = client.event_cache().unwrap();

        // Room doesn't exist. It returns an error.
        assert_matches!(
            event_cache.room(room_id.into()).await,
            Err(EventCacheError::RoomNotFound { room_id: not_found_room_id }) => {
                assert_eq!(room_id, not_found_room_id);
            }
        );

        // Now create the room.
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        // Room exists. Everything fine.
        assert!(event_cache.room(room_id.into()).await.is_ok());
    }

    /// Test that the event cache does not create reference cycles or tasks that
    /// retain its reference indefinitely, preventing it from being deallocated.
    #[cfg(not(target_family = "wasm"))]
    #[async_test]
    async fn test_no_refcycle_event_cache_tasks() {
        let client = MockClientBuilder::new(None).build().await;

        // Wait for the init tasks to die.
        sleep(Duration::from_secs(1)).await;

        let event_cache_weak = Arc::downgrade(&client.event_cache().unwrap().inner);
        assert_eq!(event_cache_weak.strong_count(), 2);

        {
            let room_id = TestRoom::Default;

            // Have the client know the room.
            let response = SyncResponseBuilder::default()
                .add_joined_room(JoinedRoomBuilder::new(room_id))
                .build_sync_response();
            client.inner.base_client.receive_sync_response(response).await.unwrap();

            let (_room_event_cache, _drop_handles) =
                client.event_cache().unwrap().room(room_id.into()).await.unwrap();
        }

        drop(client);

        // Give a bit of time for background tasks to die.
        sleep(Duration::from_secs(1)).await;

        // No strong counts should exist now that the Client has been dropped.
        assert_eq!(
            event_cache_weak.strong_count(),
            0,
            "Too many strong references to the event cache {}",
            event_cache_weak.strong_count()
        );
    }

    /// Dropping the future creating a room's caches must not leave the room
    /// state half-created, which would make every later attempt fail.
    #[async_test]
    async fn test_cancelled_caches_creation_can_be_retried() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id_a = TestRoom::Default;
        let room_id_b = TestRoom::Other;

        client.base_client().get_or_create_room(room_id_a.into(), RoomState::Joined);
        client.base_client().get_or_create_room(room_id_b.into(), RoomState::Joined);

        let event_cache = client.event_cache().unwrap();

        let (room_a, _drop_handles) = event_cache.room(room_id_a.into()).await.unwrap();

        // Hold the state write lock so that creating room B's caches waits on
        // it.
        let guard = room_a.state().write().await.unwrap();

        let mut create_b = Box::pin(event_cache.room(room_id_b.into()));
        assert!(create_b.as_mut().now_or_never().is_none());

        // Queue another writer behind room B's creation.
        let mut other_writer = Box::pin(room_a.state().write());
        assert!(other_writer.as_mut().now_or_never().is_none());

        // Room B's creation gets the lock and inserts its state. If anything
        // still has to wait after that (behind the other writer), cancel it
        // there.
        drop(guard);
        let _ = create_b.as_mut().now_or_never();
        drop(create_b);
        drop(other_writer);

        // Creating room B's caches again works.
        event_cache.room(room_id_b.into()).await.unwrap();
    }
}
