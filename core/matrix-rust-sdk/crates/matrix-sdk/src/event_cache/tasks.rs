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
    collections::HashMap,
    ops::ControlFlow,
    sync::{Arc, Weak},
};

use eyeball::Subscriber;
use matrix_sdk_base::{
    linked_chunk::OwnedLinkedChunkId, serde_helpers::extract_thread_root_from_content,
};
use ruma::{OwnedEventId, OwnedTransactionId, OwnedUserId, RoomId};
use tokio::{
    select,
    sync::{
        OwnedRwLockReadGuard,
        broadcast::{Sender, error::RecvError},
        mpsc,
    },
};
use tracing::{Instrument as _, Span, debug, error, info, info_span, instrument, trace, warn};

use super::{
    AutoShrinkMessage, Caches, CachesByRoom, EventCacheInner, RoomEventCacheLinkedChunkUpdate,
};
use crate::{
    client::WeakClient,
    event_cache::caches::room::LinkedChunkUpdateSender,
    send_queue::{LocalEchoContent, RoomSendQueueUpdate, SendQueueUpdate},
};

/// Listen to _ignore user list update changes_ to clear the rooms when a user
/// is ignored or unignored.
#[instrument(skip_all)]
pub(super) async fn ignore_user_list_update_task(
    inner: Arc<EventCacheInner>,
    mut ignore_user_list_stream: Subscriber<Vec<OwnedUserId>>,
) {
    let span = info_span!(parent: Span::none(), "ignore_user_list_update_task");
    span.follows_from(Span::current());

    async move {
        // The event cache is created with the client, before it's activated, so
        // the first update is always the ignore user list being loaded from the
        // store in `BaseClient::activate`, not an actual change made by the
        // user: skip it.
        #[allow(unused_variables)]
        let ignored = ignore_user_list_stream.next().await.unwrap_or_default();

        // The list comes from the server, and what's stored here may be the
        // only copy left. The application hides the messages of ignored users
        // instead.
        #[cfg(feature = "post-quantum")]
        inner.look_for_missed_changes(ignored, &mut ignore_user_list_stream).await;

        #[cfg(not(feature = "post-quantum"))]
        while ignore_user_list_stream.next().await.is_some() {
            info!("Received an ignore user list change");

            if let Err(err) = inner.clear_all_rooms().await {
                error!("when clearing room storage after ignore user list change: {err}");
            }
        }

        info!("Ignore user list stream has closed");
    }
    .instrument(span)
    .await;
}

/// Spawns the task that will listen to auto-shrink notifications.
///
/// The auto-shrink mechanism works this way:
///
/// - Each time there's a new subscriber to a [`RoomEventCache`], it will
///   increment the active number of subscribers to that room, see
///   `RoomEventCacheState::subscribers_handle`.
/// - When that subscriber is dropped, it will decrement that count; and notify
///   the task below if it reached 0.
/// - The task spawned here, owned by the [`EventCacheInner`], will listen to
///   such notifications that a room may be shrunk. It will attempt an
///   auto-shrink, by letting the inner state decide whether this is a good time
///   to do so (new subscribers might have spawned in the meanwhile).
///
/// [`RoomEventCache`]: super::RoomEventCache
/// [`EventCacheInner`]: super::EventCacheInner
#[instrument(skip_all)]
pub(super) async fn auto_shrink_linked_chunk_task(
    inner: Weak<EventCacheInner>,
    mut auto_shrink_receiver: mpsc::Receiver<AutoShrinkMessage>,
) {
    while let Some(message) = auto_shrink_receiver.recv().await {
        trace!(?message, "received notification to shrink");

        let Some(inner) = inner.upgrade() else {
            return;
        };

        let maybe_diffs = match message {
            AutoShrinkMessage::Room { room_id } => {
                let ControlFlow::Continue(caches) = all_caches(inner.as_ref(), &room_id).await
                else {
                    continue;
                };

                match caches.room().state().write().await {
                    Ok(mut state) => state.auto_shrink_if_no_subscribers().await,
                    Err(err) => {
                        warn!(%room_id, ?err, "Failed to get the `RoomEventCacheStateLock`");
                        continue;
                    }
                }
            }

            AutoShrinkMessage::Thread { room_id, thread_id } => {
                let ControlFlow::Continue(caches) = all_caches(inner.as_ref(), &room_id).await
                else {
                    continue;
                };

                let Ok(cache) = caches.thread(thread_id.clone()).await else {
                    warn!(%room_id, %thread_id, "Failed to get the `ThreadEventCache`");
                    continue;
                };

                match cache.state().write().await {
                    Ok(mut state) => state.auto_shrink_if_no_subscribers().await,
                    Err(err) => {
                        warn!(%room_id, ?err, "Failed to get the `ThreadEventCacheStateLock`");
                        continue;
                    }
                }
            }
        };

        match maybe_diffs {
            Ok(_diffs) => {
                // Two situations here:
                //
                // 1. No race, no subscribers have been registered, so it's safe
                //    to do nothing,
                // 2. A race, a subscriber has been created meanwhile, we **must
                //    not** send the diff to it, otherwise it can create an
                //    invalid state.
                //
                // Note that a race shouldn't be possible as we have acquired an
                // exclusive access to the state, ensuring no subscriber can be
                // created.
            }

            Err(err) => {
                // There's not much we can do here, unfortunately.
                warn!(?err, "error when attempting to shrink linked chunk");
            }
        }
    }

    info!("Auto-shrink linked chunk task has been closed, exiting");

    async fn all_caches(
        inner: &EventCacheInner,
        room_id: &RoomId,
    ) -> ControlFlow<(), OwnedRwLockReadGuard<CachesByRoom, Caches>> {
        match inner.all_caches_for_room(room_id).await {
            Ok(caches) => ControlFlow::Continue(caches),
            Err(err) => {
                warn!(?err, "Failed to get the `Caches`");
                ControlFlow::Break(())
            }
        }
    }
}

/// Handle [`SendQueueUpdate`] and [`RoomEventCacheLinkedChunkUpdate`] to update
/// the threads, for a thread the user was not subscribed to.
#[instrument(skip_all)]
pub(super) async fn thread_subscriber_task(
    client: WeakClient,
    linked_chunk_update_sender: LinkedChunkUpdateSender,
    thread_subscriber_sender: Sender<()>,
) {
    let mut send_q_rx = if let Some(client) = client.get() {
        match client.enabled_thread_subscriptions().await {
            Ok(enabled) => {
                if !enabled {
                    trace!(
                        "Thread subscriptions are not enabled, not spawning thread subscriber task"
                    );
                    return;
                }
            }

            Err(err) => {
                warn!(%err, "Failed to get whether thread subscriptions are enabled, not spawning thread subscriber task");
                return;
            }
        }

        client.send_queue().subscribe()
    } else {
        trace!("Client is shutting down, not spawning thread subscriber task");
        return;
    };

    let mut linked_chunk_rx = linked_chunk_update_sender.subscribe();

    // A mapping of local echoes (events being sent), to their thread root, if
    // they're in an in-thread reply.
    //
    // Entirely managed by `handle_thread_subscriber_send_queue_update`.
    let mut events_being_sent = HashMap::new();

    loop {
        select! {
            res = send_q_rx.recv() => {
                match res {
                    Ok(up) => {
                        if !handle_thread_subscriber_send_queue_update(&client, &thread_subscriber_sender, &mut events_being_sent, up).await {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => {
                        debug!("Linked chunk update channel has been closed, exiting thread subscriber task");
                        break;
                    }
                    Err(RecvError::Lagged(num_skipped)) => {
                        warn!(num_skipped, "Lagged behind linked chunk updates");
                    }
                }
            }

            res = linked_chunk_rx.recv() => {
                match res {
                    Ok(up) => {
                        if !handle_thread_subscriber_linked_chunk_update(&client, &thread_subscriber_sender, up).await {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => {
                        debug!("Linked chunk update channel has been closed, exiting thread subscriber task");
                        break;
                    }
                    Err(RecvError::Lagged(num_skipped)) => {
                        warn!(num_skipped, "Lagged behind linked chunk updates");
                    }
                }
            }
        }
    }
}

/// React to a given send queue update by subscribing the user to a thread, if
/// needs be (when the user sent an event in a thread they were not subscribed
/// to).
///
/// Returns a boolean indicating whether the task should keep on running or not.
#[instrument(skip(client, thread_subscriber_sender))]
async fn handle_thread_subscriber_send_queue_update(
    client: &WeakClient,
    thread_subscriber_sender: &Sender<()>,
    events_being_sent: &mut HashMap<OwnedTransactionId, OwnedEventId>,
    up: SendQueueUpdate,
) -> bool {
    let Some(client) = client.get() else {
        // Client shutting down.
        debug!("Client is shutting down, exiting thread subscriber task");
        return false;
    };

    let room_id = up.room_id;
    let Some(room) = client.get_room(&room_id) else {
        warn!(%room_id, "unknown room");
        return true;
    };

    let (thread_root, subscribe_up_to) = match up.update {
        RoomSendQueueUpdate::NewLocalEvent(local_echo) => {
            match local_echo.content {
                LocalEchoContent::Event { serialized_event, .. } => {
                    if let Some(thread_root) =
                        extract_thread_root_from_content(serialized_event.into_raw().0)
                    {
                        events_being_sent.insert(local_echo.transaction_id, thread_root);
                    }
                }
                LocalEchoContent::React { .. } => {
                    // Nothing to do, reactions don't count as a thread
                    // subscription.
                }

                LocalEchoContent::Redaction { .. } => {
                    // Nothing to do, redactions don't count as a thread
                    // subscription.
                }
            }
            return true;
        }

        RoomSendQueueUpdate::CancelledLocalEvent { transaction_id } => {
            events_being_sent.remove(&transaction_id);
            return true;
        }

        RoomSendQueueUpdate::ReplacedLocalEvent { transaction_id, new_content } => {
            if let Some(thread_root) = extract_thread_root_from_content(new_content.into_raw().0) {
                events_being_sent.insert(transaction_id, thread_root);
            } else {
                // It could be that the event isn't part of a thread anymore;
                // handle that by removing the pending transaction id.
                events_being_sent.remove(&transaction_id);
            }
            return true;
        }

        RoomSendQueueUpdate::SentEvent { transaction_id, event_id } => {
            if let Some(thread_root) = events_being_sent.remove(&transaction_id) {
                (thread_root, event_id)
            } else {
                // We don't know about the event that has been sent, so ignore
                // it.
                trace!(%transaction_id, "received a sent event that we didn't know about, ignoring");
                return true;
            }
        }

        RoomSendQueueUpdate::SendError { .. }
        | RoomSendQueueUpdate::RetryEvent { .. }
        | RoomSendQueueUpdate::MediaUpload { .. } => {
            // Nothing to do for these bad boys.
            return true;
        }
    };

    // And if we've found such a mention, subscribe to the thread up to this
    // event.
    trace!(thread = %thread_root, up_to = %subscribe_up_to, "found a new thread to subscribe to");

    if let Err(err) = room.subscribe_thread_if_needed(&thread_root, Some(subscribe_up_to)).await {
        warn!(%err, "Failed to subscribe to thread");
    } else {
        let _ = thread_subscriber_sender.send(());
    }

    true
}

/// React to a given linked chunk update by subscribing the user to a thread, if
/// needs be (when the user got mentioned in a thread reply, for a thread they
/// were not subscribed to).
///
/// Returns a boolean indicating whether the task should keep on running or not.
#[instrument(skip(client, thread_subscriber_sender))]
async fn handle_thread_subscriber_linked_chunk_update(
    client: &WeakClient,
    thread_subscriber_sender: &Sender<()>,
    up: RoomEventCacheLinkedChunkUpdate,
) -> bool {
    let Some(client) = client.get() else {
        // Client shutting down.
        debug!("Client is shutting down, exiting thread subscriber task");
        return false;
    };

    let OwnedLinkedChunkId::Thread(room_id, thread_root) = &up.linked_chunk_id else {
        trace!("received an update for a non-thread linked chunk, ignoring");
        return true;
    };

    let Some(room) = client.get_room(room_id) else {
        warn!(%room_id, "unknown room");
        return true;
    };

    let thread_root = thread_root.clone();

    let mut new_events = up.events().peekable();

    if new_events.peek().is_none() {
        // No new events, nothing to do.
        return true;
    }

    // This `PushContext` is going to be used to compute whether an in-thread
    // event would trigger a mention.
    //
    // Of course, we're not interested in an in-thread event causing a mention,
    // because it's part of a thread we've subscribed to. So the `PushContext`
    // must not include the check for thread subscriptions (otherwise it would
    // be impossible to subscribe to new threads).

    let with_thread_subscriptions = false;

    let Some(push_context) = room
        .push_context_internal(with_thread_subscriptions)
        .await
        .inspect_err(|err| {
            warn!("Failed to get push context for threads: {err}");
        })
        .ok()
        .flatten()
    else {
        warn!("Missing push context for thread subscriptions.");
        return true;
    };

    let mut subscribe_up_to = None;

    // Find if there's an event that would trigger a mention for the current
    // user, iterating from the end of the new events towards the oldest, so we
    // can find the most recent event to subscribe to.
    for ev in new_events.rev() {
        if push_context.for_event(ev.raw()).await.into_iter().any(|action| action.should_notify()) {
            let Some(event_id) = ev.event_id() else {
                // Shouldn't happen.
                continue;
            };
            subscribe_up_to = Some(event_id.to_owned());
            break;
        }
    }

    // And if we've found such a mention, subscribe to the thread up to this
    // event.
    if let Some(event_id) = subscribe_up_to {
        trace!(thread = %thread_root, up_to = %event_id, "found a new thread to subscribe to");
        if let Err(err) = room.subscribe_thread_if_needed(&thread_root, Some(event_id)).await {
            warn!(%err, "Failed to subscribe to thread");
        } else {
            let _ = thread_subscriber_sender.send(());
        }
    }

    true
}

#[cfg(feature = "experimental-search")]
fn is_redaction(event: &matrix_sdk_base::deserialized_responses::TimelineEvent) -> bool {
    let kind = event.raw().get_field::<String>("type").ok().flatten();
    kind.is_some_and(|kind| kind == "m.room.redaction")
}

/// How long to wait before trying again to write to the search index.
#[cfg(feature = "experimental-search")]
const SHORTEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(feature = "experimental-search")]
const LONGEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(60);

/// How many events of one room wait for that at most.
#[cfg(feature = "experimental-search")]
const MOST_WAITING_EVENTS: usize = 5000;

/// What the search index still has to take from one room.
///
/// Not part of the upstream SDK.
#[cfg(feature = "experimental-search")]
struct ToIndex {
    room_id: ruma::OwnedRoomId,
    events: Vec<matrix_sdk_base::event_cache::Event>,
    /// All events that are stored, instead of these.
    all: bool,
    /// So many batches of events came for it.
    batches: usize,
}

#[cfg(feature = "experimental-search")]
impl ToIndex {
    fn new(
        (room_id, events): (ruma::OwnedRoomId, Vec<matrix_sdk_base::event_cache::Event>),
    ) -> Self {
        Self { room_id, all: events.is_empty(), events, batches: 1 }
    }

    fn add(&mut self, other: Self) {
        self.batches += other.batches;
        // Too many to keep them here. They are all in the store.
        self.all |= other.all || self.events.len() >= MOST_WAITING_EVENTS;
        if self.all {
            self.events.clear();
        } else {
            self.events.extend(other.events);
        }
    }
}

/// How long deletions wait for more of them.
#[cfg(feature = "experimental-search")]
const DELETIONS_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// How many events are written at once, about.
#[cfg(feature = "experimental-search")]
const MOST_EVENTS_AT_ONCE: usize = 256;

/// Takes the [`Event`]s sent to the search index and passes them to the
/// [`RoomIndex`] of their room, which will add/remove/edit them in the index
/// based on their type.
///
/// [`Event`]: matrix_sdk_base::event_cache::Event
/// [`RoomIndex`]: matrix_sdk_search::index::RoomIndex
#[cfg(feature = "experimental-search")]
#[instrument(skip_all)]
pub(super) async fn search_indexing_task(
    client: WeakClient,
    mut search_index_receiver: mpsc::UnboundedReceiver<(
        ruma::OwnedRoomId,
        Vec<matrix_sdk_base::event_cache::Event>,
    )>,
) {
    // Not part of the upstream SDK: what couldn't be written, on a full disk for
    // example, is tried again. Nothing else brings it, so without that no search
    // would ever find it. All of a room goes in the order in which it came.
    let mut waiting: Vec<ToIndex> = Vec::new();
    let mut next_try = tokio::time::Instant::now();
    let mut last_try = next_try;
    let mut pause = SHORTEST_PAUSE;
    let anew = match client.get() {
        Some(client) => client.search_index().news_of_anew(),
        None => return,
    };

    loop {
        let (again, todo) = tokio::select! {
            received = search_index_receiver.recv() => {
                let Some(first) = received else { return };

                // Not part of the upstream SDK: whatever came in meanwhile goes along. Each
                // write takes a while, however little there is to write, and messages can come
                // in faster than that. They'd wait here in clear text, more and more of them.
                let mut todo: Vec<ToIndex> = Vec::new();
                let mut count = 0;
                let mut next = Some(first);

                while let Some(more) = next.map(ToIndex::new) {
                    count += more.events.len();

                    let earlier = waiting.iter_mut().find(|one| one.room_id == more.room_id);

                    if let Some(earlier) = earlier {
                        earlier.add(more);
                        // Whatever comes in says that it may be worth another try. The pauses
                        // are for the time when nothing happens.
                        next_try = next_try.min(last_try + SHORTEST_PAUSE);
                    } else if let Some(same) =
                        todo.iter_mut().find(|one| one.room_id == more.room_id)
                    {
                        same.add(more);
                    } else {
                        todo.push(more);
                    }

                    next = if count < MOST_EVENTS_AT_ONCE {
                        search_index_receiver.try_recv().ok()
                    } else {
                        None
                    };
                }

                if todo.is_empty() {
                    continue;
                }

                // Not part of the upstream SDK: what was deleted goes from the files at
                // once, and for that the whole index of a chat is written anew. Where
                // messages disappear by themselves, many go one after the other.
                let only_deletions = |one: &ToIndex| !one.all && one.events.iter().all(is_redaction);
                let until = tokio::time::Instant::now() + DELETIONS_WAIT;

                while todo.iter().all(only_deletions) && count < MOST_EVENTS_AT_ONCE {
                    let Ok(Some(more)) =
                        tokio::time::timeout_at(until, search_index_receiver.recv()).await
                    else {
                        break;
                    };
                    let more = ToIndex::new(more);
                    count += more.events.len();
                    let waits = waiting.iter_mut().find(|one| one.room_id == more.room_id);
                    let same = todo.iter_mut().find(|one| one.room_id == more.room_id);

                    match waits.or(same) {
                        Some(same) => same.add(more),
                        None => todo.push(more),
                    }
                }

                (false, todo)
            }
            // A search has found an index that couldn't be opened. See below.
            _ = anew.notified() => (false, Vec::new()),
            _ = tokio::time::sleep_until(next_try), if !waiting.is_empty() => {
                (true, std::mem::take(&mut waiting))
            }
        };

        let mut failed = false;
        last_try = tokio::time::Instant::now();

        for mut one in todo {
            let room_id = one.room_id.clone();

            let Some(client) = client.get() else {
                trace!("Client is shutting down, exiting search task");
                return;
            };

            let Some(event_cache) = client.event_cache() else {
                error!("EventCache must be enabled since this task runs");
                return;
            };

            let maybe_room = client.get_room(&room_id);

            let Some(room) = maybe_room else {
                warn!(get_room = %room_id, "Failed to get room while indexing: {maybe_room:?}");
                let sender = &event_cache.inner.linked_chunk_update_sender;
                sender.has_indexed(&room_id, one.batches).await;
                continue;
            };

            let maybe_room_cache = event_cache.room(&room_id).await;

            let Ok((room_cache, _drop_handles)) = maybe_room_cache else {
                warn!(for_room = %room_id, "Failed to get RoomEventCache, trying again: {maybe_room_cache:?}");
                waiting.push(one);
                failed = true;
                continue;
            };

            // The chat, or one of its events, can be gone by now.
            if again {
                let mut still_there = Vec::with_capacity(one.events.len());

                for event in std::mem::take(&mut one.events) {
                    let Some(event_id) = event.event_id() else { continue };

                    match room_cache.find_event(event_id).await {
                        Ok(Some(event)) => still_there.push(event),
                        // One that this device made up by itself is in no store. Without it
                        // the words would stay in the index for good.
                        Ok(None) if is_redaction(&event) => still_there.push(event),
                        Ok(None) => {}
                        // It can't be read either at the moment.
                        Err(_) => still_there.push(event),
                    }
                }

                one.events = still_there;
            }

            let redaction_rules = room.clone_info().room_version_rules_or_default().redaction;

            let index = client.search_index();
            let result = if one.all {
                match event_cache.stored_events(&room_id).await {
                    Ok(events) => {
                        index.index_again(events, &room_cache, &room_id, &redaction_rules).await
                    }
                    Err(error) => {
                        warn!(for_room = %room_id, "Failed to read a room for indexing, trying again: {error}");
                        waiting.push(one);
                        failed = true;
                        continue;
                    }
                }
            } else {
                index
                    .bulk_handle_timeline_event(
                        one.events.iter().cloned(),
                        &room_cache,
                        &room_id,
                        &redaction_rules,
                    )
                    .await
            };

            if let Err(err) = result {
                error!("Failed to handle events for indexing, trying again: {err}");
                waiting.push(one);
                failed = true;
            } else {
                let sender = &event_cache.inner.linked_chunk_update_sender;
                sender.has_indexed(&room_id, one.batches).await;
            }
        }

        if let Some(client) = client.get() {
            let anew: Vec<_> = client.search_index().began_anew().await.into_iter().collect();
            // Counted like news, so that a search meanwhile says that something is missing.
            if !anew.is_empty()
                && let Some(event_cache) = client.event_cache()
            {
                event_cache.inner.linked_chunk_update_sender.index_again(anew).await;
            }
        }

        if waiting.is_empty() {
            pause = SHORTEST_PAUSE;
        } else if failed {
            next_try = tokio::time::Instant::now() + pause;
            pause = (2 * pause).min(LONGEST_PAUSE);
        } else {
            // This one could be written, so the others can too.
            next_try = last_try;
        }
    }
}
