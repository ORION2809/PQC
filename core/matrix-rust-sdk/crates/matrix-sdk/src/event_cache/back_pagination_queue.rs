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

//! A single component that owns one background task and executes
//! back-pagination requests coming from various components (search,
//! latest event, read receipt).
//!
//! Callers enqueue a [`BackPaginationRequest`] describing which room to
//! back-paginate, at which priority, and until when and they get a
//! [`BackPaginationHandle`] to await. Each consumer builds its own requests, in
//! its own module; this one only schedules and runs them.
//!
//! The executor:
//! - runs at most [`EventCacheConfig::max_concurrent_back_paginations`]
//!   requests concurrently
//! - schedules by [`Priority`], higher first, FIFO within a priority
//! - never runs two requests for the same room concurrently
//! - deduplicates by room *and* priority: a request for a room already queued
//!   or running at the same priority is coalesced onto that run, so both
//!   callers await and share its result rather than paginating the same history
//!   twice.
//!
//! A running request is never preempted, so a queued request only starts once
//! the current run for its room ends. Consumers bound their own runs with a
//! [`BackPaginationRequest::limit`] or a stop predicate that fires
//! once they have what they want.

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
    num::NonZeroUsize,
    ops::ControlFlow,
    sync::{Arc, Weak},
    time::Duration,
};

use matrix_sdk_base::{RoomState, locks::Mutex, task_monitor::TaskMonitor};
use matrix_sdk_common::executor::{AbortOnDrop, JoinHandleExt as _, spawn};
use ruma::{EventId, OwnedEventId, OwnedRoomId, RoomId};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, info, instrument, trace, warn};

use super::{EventCacheInner, caches::pagination::BackPaginationOutcome};
use crate::sleep::sleep;

/// Number of events requested per background pagination batch.
pub(crate) const BATCH_SIZE: u16 = 30;

/// Priority of a [`BackPaginationRequest`], relative to the others in the
/// queue.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Priority {
    /// Lowest priority: will run slowly when no higher priority requests are
    /// pending.
    Low,
    /// Default priority. Higher than [`Self::Low`] and lower than
    /// [`Self::High`].
    Normal,
    /// Highest priority: will run before any other pending request.
    High,
}

/// When a single room's back-pagination run should stop: a predicate over each
/// freshly loaded batch.
///
/// Each consumer supplies its own (a suitable latest-event candidate is loaded,
/// a read receipt's target event id shows up, the batch is old enough for the
/// search backfill). A predicate that never fires leaves the run bounded only
/// by `limit`, the start of the timeline, or cancellation.
pub(crate) type StopCondition = Box<dyn FnMut(&BackPaginationOutcome) -> ControlFlow<()> + Send>;

/// A request to back-paginate one room, enqueued on the
/// [`BackPaginationQueue`].
pub(crate) struct BackPaginationRequest {
    /// The room to back-paginate.
    pub room_id: OwnedRoomId,
    /// Scheduling priority.
    pub priority: Priority,
    /// When to stop.
    pub stop: StopCondition,
    /// Number of events to request per pagination.
    pub batch_size: u16,
    /// Maximum number of paginations for this request.
    pub limit: BackPaginationLimit,
    /// Not part of the upstream SDK: only what is missing after this event is
    /// asked for.
    pub up_to: Option<OwnedEventId>,
}

/// Not part of the upstream SDK: number of network paginations allowed to fill
/// a gap, before other rooms get their turn.
const GAP_MAX_BATCHES: usize = 10;
/// Not part of the upstream SDK: so many empty pages in a row are followed.
const MOST_EMPTY_PAGES: usize = 10;
/// Not part of the upstream SDK: how long to wait after a failure, at first and
/// at most.
const GAP_FIRST_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });
/// Not part of the upstream SDK: how long others have before a large gap goes
/// on.
const GAP_SHORT_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });
const GAP_LONGEST_PAUSE: Duration = Duration::from_secs(5 * 60);

impl BackPaginationQueue {
    /// Not part of the upstream SDK: ask for what is missing between this event
    /// and the newest ones. Until it's here, nobody finds it, and a message
    /// from before that was deleted or changed meanwhile stands there as it was.
    ///
    /// When the connection breaks meanwhile, it asks again, for as long as the
    /// queue is there.
    pub(super) fn fill_gap(&self, room_id: &RoomId, last_before: &EventId) {
        let request = |room_id: &RoomId, last_before: &EventId| BackPaginationRequest {
            room_id: room_id.to_owned(),
            priority: Priority::Low,
            stop: Box::new(|_| ControlFlow::Continue(())),
            batch_size: BATCH_SIZE,
            limit: BackPaginationLimit::NetworkOnly(GAP_MAX_BATCHES),
            up_to: Some(last_before.to_owned()),
        };

        let mut handle = match self.enqueue(request(room_id, last_before)) {
            Ok(handle) => handle,
            Err(err) => return warn!(%room_id, "couldn't ask for what is missing: {err}"),
        };
        let queue = Arc::downgrade(&self.inner);
        let (room_id, last_before) = (room_id.to_owned(), last_before.to_owned());

        spawn(async move {
            let mut pause = GAP_FIRST_PAUSE;
            let mut came_empty = 0;
            loop {
                match handle.join().await.reason {
                    BackPaginationStopReason::Failed => {
                        sleep(pause).await;
                        pause = (pause * 2).min(GAP_LONGEST_PAUSE);
                    }
                    // Another run can have taken the newer gap out of its hands, and
                    // this one looked for it in vain. The older one is still there.
                    BackPaginationStopReason::NoDataAvailable if came_empty < MOST_EMPTY_PAGES => {
                        came_empty += 1;
                        sleep(pause).await;
                        pause = (pause * 2).min(GAP_LONGEST_PAUSE);
                    }
                    // A larger gap. It goes on where it stopped.
                    BackPaginationStopReason::LimitReached => {
                        sleep(GAP_SHORT_PAUSE).await;
                        pause = GAP_FIRST_PAUSE;
                    }
                    _ => return,
                }
                let Some(inner) = queue.upgrade() else { return };
                let Ok(again) = (Self { inner }).enqueue(request(&room_id, &last_before)) else {
                    return;
                };
                handle = again;
            }
        });
    }

    /// Not part of the upstream SDK: ask for a part of what was said before the
    /// first event that is here, after everything else that waits.
    pub(super) async fn fetch_history(&self, room_id: &RoomId) -> History {
        let handle = self.enqueue(BackPaginationRequest {
            room_id: room_id.to_owned(),
            priority: Priority::Low,
            stop: Box::new(|_| ControlFlow::Continue(())),
            batch_size: BATCH_SIZE,
            limit: BackPaginationLimit::NetworkOnly(GAP_MAX_BATCHES),
            up_to: None,
        });
        let Ok(handle) = handle else { return History::Failed };
        match handle.join().await.reason {
            BackPaginationStopReason::ReachedTimelineStart
            | BackPaginationStopReason::NoDataAvailable
            | BackPaginationStopReason::Skipped => History::Complete,
            // It can also have been the request for a gap.
            BackPaginationStopReason::LimitReached | BackPaginationStopReason::StopConditionMet => {
                History::HasMore
            }
            BackPaginationStopReason::Failed | BackPaginationStopReason::Cancelled => {
                History::Failed
            }
        }
    }
}

/// Not part of the upstream SDK: what became of
/// [`EventCache::fetch_history`][super::EventCache::fetch_history].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// All that the server has is here.
    Complete,
    /// There is more to ask for.
    HasMore,
    /// The server didn't answer, for example.
    Failed,
}

/// A limit on the number of paginations of a [`BackPaginationRequest`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum BackPaginationLimit {
    /// No limit: paginate until the stop condition, the start of the
    /// timeline, or cancellation.
    Unbounded,
    /// Every pagination counts, whether it reloads from the store or hits the
    /// network.
    StoreAndNetwork(usize),
    /// Only paginations that hit the network count.
    ///
    /// Used by the search backfill, so that it runs straight through everything
    /// we have in the store and keeps going until it covers events we don't
    /// have yet, instead of re-paginating the same stored events on every
    /// run.
    NetworkOnly(usize),
}

impl BackPaginationLimit {
    /// How much this pagination counts towards the limit.
    fn count(&self, outcome: &BackPaginationOutcome) -> usize {
        match self {
            Self::Unbounded => 0,
            Self::StoreAndNetwork(_) => 1,
            Self::NetworkOnly(_) => usize::from(outcome.from_network),
        }
    }

    /// Whether `paginations` counted paginations reach the limit.
    fn is_reached(&self, paginations: usize) -> bool {
        match self {
            Self::Unbounded => false,
            Self::StoreAndNetwork(max) | Self::NetworkOnly(max) => paginations >= *max,
        }
    }
}

#[cfg(not(tarpaulin_include))]
impl std::fmt::Debug for BackPaginationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackPaginationRequest")
            .field("room_id", &self.room_id)
            .field("priority", &self.priority)
            .field("batch_size", &self.batch_size)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// Why a single room's back-pagination run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackPaginationStopReason {
    /// Reached the start of the room's timeline; nothing more to load.
    ReachedTimelineStart,
    /// The request's [`StopCondition`] was met.
    StopConditionMet,
    /// Hit the `limit` without satisfying the stop condition or reaching the
    /// start of the timeline. More work likely remains; safe to retry later.
    LimitReached,
    /// A pagination returned no events (e.g. a gap with no token to resolve it
    /// yet). Not an error; there's simply nothing to load right now.
    NoDataAvailable,
    /// Setting up or running the pagination failed.
    Failed,
    /// The request was cancelled.
    Cancelled,
    /// The room isn't worth back-paginating: it's a space, which has no
    /// messages to load, or the user isn't joined to it.
    Skipped,
}

/// The result of running a single [`BackPaginationRequest`] to completion.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct BackPaginationRunResult {
    /// Why the run ended.
    pub reason: BackPaginationStopReason,
}

/// Identifies a coalescable run i.e. a room back-paginated at a given priority.
///
/// Not part of the upstream SDK: and up to a given event. Whoever asks for what
/// is missing after an older one has nothing of a run that stops before that.
type RequestCoalescingKey = (OwnedRoomId, Priority, Option<OwnedEventId>);

fn key_of(request: &BackPaginationRequest) -> RequestCoalescingKey {
    (request.room_id.clone(), request.priority, request.up_to.clone())
}

/// A handle to an enqueued [`BackPaginationRequest`]. Dropping the last handle
/// for a request cancels it.
pub(crate) struct BackPaginationHandle {
    /// Cancels the request once every handle sharing it is dropped, unless
    /// disarmed by [`BackPaginationHandle::detach`].
    guard: Arc<DropGuard>,
    // Only read by `join`, which the consumers awaiting a result are landing
    // with.
    #[allow(dead_code)]
    completion: Option<oneshot::Receiver<BackPaginationRunResult>>,
}

#[cfg(not(tarpaulin_include))]
impl std::fmt::Debug for BackPaginationHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackPaginationHandle").finish_non_exhaustive()
    }
}

impl BackPaginationHandle {
    /// Let the request run to completion instead of cancelling it, for callers
    /// that don't care about its result.
    ///
    /// Only the last handle for a request can disarm its cancellation; while
    /// other handles are alive they keep the request running anyway.
    pub(crate) fn detach(self) {
        if let Some(guard) = Arc::into_inner(self.guard) {
            guard.disarm();
        }
    }

    /// Await the request's completion, returning why it ended.
    #[allow(dead_code)]
    pub(crate) async fn join(mut self) -> BackPaginationRunResult {
        let cancelled = BackPaginationRunResult { reason: BackPaginationStopReason::Cancelled };
        match self.completion.take() {
            Some(completion) => completion.await.unwrap_or(cancelled),
            None => cancelled,
        }
    }
}

/// A bounded queue of back-pagination requests, ordered by priority.
#[derive(Clone)]
pub struct BackPaginationQueue {
    inner: Arc<BackPaginationQueueInner>,
}

struct BackPaginationQueueInner {
    sender: mpsc::UnboundedSender<SchedulerEvent>,
    /// The cancellation shared by all the handles of a coalescing key, so a run
    /// is only cancelled once every caller waiting on it has dropped its
    /// handle.
    ///
    /// This only tracks handle lifetimes; the scheduler stays authoritative for
    /// whether a request actually coalesces onto an existing run.
    cancellations: Mutex<HashMap<RequestCoalescingKey, SharedCancellation>>,
    task: matrix_sdk_base::task_monitor::BackgroundTaskHandle,
}

/// The cancellation of a single coalescable run.
struct SharedCancellation {
    /// Handed to the run, cancelled when the last `guard` below is dropped.
    token: CancellationToken,
    /// Weak, because the guard is owned by the handles: once they're all gone
    /// the token fires and this entry is stale.
    guard: Weak<DropGuard>,
}

#[cfg(not(tarpaulin_include))]
impl std::fmt::Debug for BackPaginationQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackPaginationQueue").finish_non_exhaustive()
    }
}

impl BackPaginationQueue {
    /// Create the queue and spawn its executor task.
    pub(super) fn new(
        event_cache: Weak<EventCacheInner>,
        max_concurrent: NonZeroUsize,
        task_monitor: &TaskMonitor,
    ) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();

        // The scheduler holds a sender of its own, to be handed to the runs it
        // spawns, so the channel never closes on its own: the task runs until
        // the queue is dropped, which aborts it.
        let task = task_monitor
            .spawn_infinite_task(
                "event_cache::back_pagination_queue",
                scheduler(event_cache, receiver, sender.clone(), max_concurrent.get()),
            )
            .abort_on_drop();

        Self {
            inner: Arc::new(BackPaginationQueueInner {
                sender,
                cancellations: Mutex::new(HashMap::new()),
                task,
            }),
        }
    }

    /// Enqueue a new request returning a handle to await it. A request for a
    /// room already queued or running at the same priority is coalesced onto
    /// that run rather than starting a second one.
    pub(crate) fn enqueue(
        &self,
        request: BackPaginationRequest,
    ) -> Result<BackPaginationHandle, BackPaginationQueueError> {
        let key = key_of(&request);
        let (token, guard) = cancellation_for(&self.inner.cancellations, key);

        let (completion_tx, completion_rx) = oneshot::channel();
        let submitted = SubmittedRequest { request, token, completion: completion_tx };

        self.inner
            .sender
            .send(SchedulerEvent::Submitted(submitted))
            .map_err(|_| BackPaginationQueueError::ShutDown)?;

        Ok(BackPaginationHandle { guard, completion: Some(completion_rx) })
    }

    /// Stop the queue for good.
    ///
    /// This aborts its executor, which cancels the running requests and drops
    /// the queued ones. New requests are rejected with
    /// [`BackPaginationQueueError::ShutDown`].
    pub(super) fn shut_down(&self) {
        self.inner.task.abort();
    }
}

/// The cancellation shared by every handle for `key`, created if this is the
/// first live one.
///
/// Requests that coalesce onto the same run must not be able to cancel each
/// other, so they all hold a clone of one guard and the run is only cancelled
/// once the last of them is dropped.
fn cancellation_for(
    cancellations: &Mutex<HashMap<RequestCoalescingKey, SharedCancellation>>,
    key: RequestCoalescingKey,
) -> (CancellationToken, Arc<DropGuard>) {
    let mut cancellations = cancellations.lock();

    if let Some(existing) = cancellations.get(&key)
        && let Some(guard) = existing.guard.upgrade()
    {
        return (existing.token.clone(), guard);
    }

    // Forget the keys whose handles are all gone, while we're holding the lock.
    cancellations.retain(|_, cancellation| cancellation.guard.strong_count() > 0);

    let token = CancellationToken::new();
    let guard = Arc::new(token.clone().drop_guard());
    cancellations
        .insert(key, SharedCancellation { token: token.clone(), guard: Arc::downgrade(&guard) });

    (token, guard)
}

/// An error happening while interacting with the [`BackPaginationQueue`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum BackPaginationQueueError {
    /// The queue's executor isn't running anymore, so no new request can be
    /// enqueued.
    #[error("the back-pagination queue executor is not running")]
    ShutDown,
}

/// Everything the scheduler reacts to, on a single channel so it can wait on
/// one `recv_many` rather than selecting over two receivers.
enum SchedulerEvent {
    /// A caller enqueued a new request.
    Submitted(SubmittedRequest),
    /// A run finished: free its room and hand its result to every waiter.
    Finished(RequestCoalescingKey, BackPaginationRunResult),
}

/// A request as it arrives on the queue's channel, before the scheduler has
/// assigned it a sequence number or decided whether to coalesce it.
struct SubmittedRequest {
    request: BackPaginationRequest,
    token: CancellationToken,
    completion: oneshot::Sender<BackPaginationRunResult>,
}

/// A [`BackPaginationRequest`] admitted to the scheduler, holding the sequence
/// number and request details.
struct PendingRequest {
    request: BackPaginationRequest,
    /// Insertion order, assigned by the scheduler, for FIFO within a priority.
    seq: u64,
    token: CancellationToken,
}

impl PartialEq for PendingRequest {
    fn eq(&self, other: &Self) -> bool {
        self.request.priority == other.request.priority && self.seq == other.seq
    }
}

impl Eq for PendingRequest {}

impl PartialOrd for PendingRequest {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PendingRequest {
    fn cmp(&self, other: &Self) -> Ordering {
        // Higher priority first, then earlier `seq` first
        self.request.priority.cmp(&other.request.priority).then_with(|| other.seq.cmp(&self.seq))
    }
}

/// The executor schedules requests by priority, bounded concurrency at one run
/// per room at a time.
#[instrument(skip_all)]
async fn scheduler(
    event_cache: Weak<EventCacheInner>,
    mut receiver: mpsc::UnboundedReceiver<SchedulerEvent>,
    sender: mpsc::UnboundedSender<SchedulerEvent>,
    max_concurrent: usize,
) {
    trace!("Spawning the back-pagination queue executor");

    let mut pending_requests: BinaryHeap<PendingRequest> = BinaryHeap::new();
    // The tasks of the currently running requests, keyed by room: also the set
    // of rooms that can't take another run right now. Dropping the scheduler
    // aborts all of them.
    let mut active_requests: HashMap<OwnedRoomId, AbortOnDrop<()>> = HashMap::new();
    let mut next_seq: u64 = 0;

    // Completion senders for every request the scheduler knows about (queued or
    // running), keyed by room and priority. A duplicate request coalesces onto
    // the existing run by adding its completion sender here rather than
    // starting a second run. When the run finishes every waiter for the key
    // receives the same result.
    let mut waiters: HashMap<RequestCoalescingKey, Vec<oneshot::Sender<BackPaginationRunResult>>> =
        HashMap::new();

    // At most `max_concurrent` runs are in flight, so there's never a reason to
    // drain more than that in one go.
    let mut events = Vec::with_capacity(max_concurrent);

    loop {
        // Schedule as many pending requests as the concurrency budget allows,
        // never starting a second run for a room that's already running one.
        schedule(
            &event_cache,
            &mut pending_requests,
            &mut active_requests,
            max_concurrent,
            &sender,
        );

        // Unreachable while this task holds `sender`, but guards against a hot
        // loop if that ever stops being true.
        if receiver.recv_many(&mut events, max_concurrent).await == 0 {
            info!("Back-pagination queue channel closed, exiting");
            break;
        }

        for event in events.drain(..) {
            match event {
                SchedulerEvent::Submitted(submitted) => {
                    let key = key_of(&submitted.request);

                    if try_coalesce(&mut waiters, &key, submitted.completion) {
                        trace!(
                            room_id = %key.0,
                            priority = ?key.1,
                            "coalesced back-pagination request onto an existing run"
                        );
                        continue;
                    }

                    pending_requests.push(PendingRequest {
                        request: submitted.request,
                        seq: next_seq,
                        token: submitted.token,
                    });
                    next_seq += 1;
                }

                SchedulerEvent::Finished(key, result) => {
                    active_requests.remove(&key.0);
                    // Fan the single run's result out to every coalesced
                    // waiter.
                    if let Some(senders) = waiters.remove(&key) {
                        for waiter in senders {
                            let _ = waiter.send(result);
                        }
                    }
                }
            }
        }
    }
}

/// Coalesce a new caller's `completion` onto an existing run for `key`, or
/// admit it as the first waiter of a new run.
///
/// Requests sharing a [`RequestCoalescingKey`] are functionally
/// interchangeable, so only one run is needed; extra callers wait on the same
/// result. Different priorities for the same room have different keys, so they
/// never coalesce. A busy room must still let a higher-priority request wait
/// its turn.
fn try_coalesce(
    waiters: &mut HashMap<RequestCoalescingKey, Vec<oneshot::Sender<BackPaginationRunResult>>>,
    key: &RequestCoalescingKey,
    completion: oneshot::Sender<BackPaginationRunResult>,
) -> bool {
    match waiters.get_mut(key) {
        Some(existing) => {
            existing.push(completion);
            true
        }
        None => {
            waiters.insert(key.to_owned(), vec![completion]);
            false
        }
    }
}

/// Pop and spawn every currently-schedulable request.
fn schedule(
    event_cache: &Weak<EventCacheInner>,
    pending_requests: &mut BinaryHeap<PendingRequest>,
    active_requests: &mut HashMap<OwnedRoomId, AbortOnDrop<()>>,
    max_concurrent: usize,
    sender: &mpsc::UnboundedSender<SchedulerEvent>,
) {
    for request in next_runnable(pending_requests, active_requests, max_concurrent) {
        let key = key_of(&request.request);

        trace!(
            room_id = %key.0,
            priority = ?key.1,
            active = active_requests.len(),
            queued = pending_requests.len(),
            "back-pagination scheduled"
        );

        let room_id = key.0.clone();
        let event_cache = event_cache.clone();
        let sender = sender.clone();
        let task = spawn(async move {
            let result = run_request(&event_cache, request.request, &request.token).await;
            // The scheduler owns the completion senders (for coalescing), so
            // hand it the result to fan out to every waiter for this key.
            let _ = sender.send(SchedulerEvent::Finished(key, result));
        });

        active_requests.insert(room_id, task.abort_on_drop());
    }
}

/// Pick the requests that can start right now, highest priority first: bounded
/// by `max_concurrent` total in flight, and never two runs for the same room.
///
/// Requests popped but not yet runnable (their room is busy) are pushed back
/// onto the heap.
// Generic over the map's value type so the scheduling tests don't need a
// runtime to build a task handle; only the keys matter here.
fn next_runnable<T>(
    pending_requests: &mut BinaryHeap<PendingRequest>,
    active_requests: &HashMap<OwnedRoomId, T>,
    max_concurrent: usize,
) -> Vec<PendingRequest> {
    let mut picked: Vec<PendingRequest> = Vec::new();
    let mut skipped = Vec::new();

    while active_requests.len() + picked.len() < max_concurrent {
        let Some(request) = pending_requests.pop() else {
            break;
        };

        let room_id = &request.request.room_id;
        if active_requests.contains_key(room_id)
            || picked.iter().any(|other| other.request.room_id == *room_id)
        {
            // This room is busy, try it again next round.
            skipped.push(request);
            continue;
        }

        picked.push(request);
    }

    pending_requests.extend(skipped);

    picked
}

/// Back-paginate one room until its [`StopCondition`], the start of the
/// timeline, the batch budget, or cancellation.
#[instrument(skip_all, fields(room_id = %request.room_id, priority = ?request.priority))]
async fn run_request(
    event_cache: &Weak<EventCacheInner>,
    mut request: BackPaginationRequest,
    token: &CancellationToken,
) -> BackPaginationRunResult {
    // Cancelled while still queued, nothing to do.
    if token.is_cancelled() {
        return BackPaginationRunResult { reason: BackPaginationStopReason::Cancelled };
    }

    // Grab an owned `RoomPagination`, dropping the caches guard immediately so
    // we don't hold the room lock across network paginations.
    //
    // Also keep a subscription to the room for the whole run: dropping it when
    // this function returns triggers an auto-shrink of the room's linked chunk
    // if nobody else is subscribed, so backfilled events don't linger in
    // memory.
    let (room, pagination, _subscriber) = {
        let Some(inner) = event_cache.upgrade() else {
            return BackPaginationRunResult { reason: BackPaginationStopReason::Cancelled };
        };
        if let Ok(client) = inner.client()
            && let Some(room) = client.get_room(&request.room_id)
            && (room.is_space() || room.state() != RoomState::Joined)
        {
            debug!("skipping back-pagination for a space or a non-joined room");
            return BackPaginationRunResult { reason: BackPaginationStopReason::Skipped };
        }
        let room = match inner.all_caches_for_room(&request.room_id).await {
            Ok(caches) => caches.room().clone(),
            Err(err) => {
                warn!("no caches for room while back-paginating: {err}");
                return BackPaginationRunResult { reason: BackPaginationStopReason::Failed };
            }
        };
        let subscriber = match room.subscribe().await {
            Ok((_events, subscriber)) => subscriber,
            Err(err) => {
                warn!("couldn't subscribe to the room while back-paginating: {err}");
                return BackPaginationRunResult { reason: BackPaginationStopReason::Failed };
            }
        };
        let pagination = room.pagination();
        (room, pagination, subscriber)
    };

    let mut paginations = 0usize;
    let mut empty_pages = 0usize;

    let reason = loop {
        if token.is_cancelled() {
            break BackPaginationStopReason::Cancelled;
        }

        if let Some(event_id) = &request.up_to
            && room.has_all_after(event_id).await
        {
            break BackPaginationStopReason::StopConditionMet;
        }

        let outcome = match pagination.run_backwards_once(request.batch_size).await {
            Ok(outcome) => outcome,
            Err(err) => {
                warn!("back-pagination failed: {err}");
                break BackPaginationStopReason::Failed;
            }
        };

        if let Some(event_id) = &request.up_to
            && outcome.events.iter().any(|event| event.event_id() == Some(event_id))
        {
            break BackPaginationStopReason::StopConditionMet;
        }

        // Reaching the start of the timeline can still come with a last batch
        // of events, so let the stop condition see it before ending the run.
        if (request.stop)(&outcome).is_break() {
            break BackPaginationStopReason::StopConditionMet;
        }

        if outcome.reached_start {
            break BackPaginationStopReason::ReachedTimelineStart;
        }

        // Not part of the upstream SDK: the server leaves out what people wrote
        // whom the user has blocked, so a page of it can be empty, and there's more
        // before it. A server that goes on like that for ever has an end, too.
        if outcome.events.is_empty() {
            empty_pages += 1;
            if !outcome.from_network || empty_pages >= MOST_EMPTY_PAGES {
                break BackPaginationStopReason::NoDataAvailable;
            }
        } else {
            empty_pages = 0;
        }

        paginations += request.limit.count(&outcome);
        if request.limit.is_reached(paginations) {
            break BackPaginationStopReason::LimitReached;
        }
    };

    debug!(?reason, "back-pagination run finished");

    BackPaginationRunResult { reason }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::{
        collections::HashMap,
        ops::ControlFlow,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
        },
    };

    use matrix_sdk_base::{
        RoomState,
        event_cache::{
            Gap,
            store::{EventCacheStore as _, MemoryStore},
        },
        linked_chunk::{ChunkIdentifier, LinkedChunkId, Position, Update},
        locks::Mutex,
        store::StoreConfig,
    };
    use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
    use matrix_sdk_test::{JoinedRoomBuilder, TestRoom, async_test, event_factory::EventFactory};
    use ruma::{
        EventId, RoomId, event_id, events::room::message::RedactedRoomMessageEventContent, user_id,
    };

    use super::{
        BackPaginationLimit, BackPaginationRequest, BackPaginationStopReason, History,
        PendingRequest, Priority, cancellation_for, next_runnable, try_coalesce,
    };
    use crate::{
        Client,
        test_utils::mocks::{MatrixMockServer, RoomMessagesResponseTemplate},
    };

    /// Build a queued request for a room, at a priority, with an insertion seq.
    fn queued(room_id: TestRoom, priority: Priority, seq: u64) -> PendingRequest {
        PendingRequest {
            request: BackPaginationRequest {
                room_id: room_id.into(),
                priority,
                // Scheduling tests never evaluate the stop condition.
                stop: Box::new(|_| ControlFlow::Continue(())),
                batch_size: 10,
                limit: BackPaginationLimit::Unbounded,
                up_to: None,
            },
            seq,
            token: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// `next_runnable` serves highest priority first, then FIFO within a
    /// priority.
    #[test]
    fn test_scheduling_priority_and_fifo() {
        use std::collections::BinaryHeap;

        let (a, b, c, d) = (TestRoom::Default, TestRoom::Other, TestRoom::V12, TestRoom::Invited);

        let mut pending_requests = BinaryHeap::new();
        // Push out of priority order, with monotonic seqs.
        pending_requests.push(queued(a, Priority::Low, 0));
        pending_requests.push(queued(b, Priority::High, 1));
        pending_requests.push(queued(c, Priority::Normal, 2));
        pending_requests.push(queued(d, Priority::High, 3));

        let active_requests: HashMap<_, ()> = HashMap::new();
        let picked: Vec<_> = next_runnable(&mut pending_requests, &active_requests, 10)
            .into_iter()
            .map(|r| r.request.room_id)
            .collect();

        // High first (b before d by FIFO), then Normal, then Low.
        assert_eq!(picked, [b, d, c, a]);
    }

    /// `next_runnable` never returns more than `max_concurrent`.
    #[test]
    fn test_scheduling_respects_concurrency_cap() {
        use std::collections::BinaryHeap;

        let mut pending_requests = BinaryHeap::new();
        for (i, room) in [TestRoom::Default, TestRoom::Other, TestRoom::V12].into_iter().enumerate()
        {
            pending_requests.push(queued(room, Priority::Normal, i as u64));
        }

        let active_requests: HashMap<_, ()> = HashMap::new();
        let picked = next_runnable(&mut pending_requests, &active_requests, 2);

        assert_eq!(picked.len(), 2);
        // The third request stays queued.
        assert_eq!(pending_requests.len(), 1);
    }

    /// `next_runnable` won't start a room that's already active, nor two runs
    /// for the same room in one pass.
    #[test]
    fn test_scheduling_per_room_single_flight() {
        use std::collections::BinaryHeap;

        let (a, b) = (TestRoom::Default, TestRoom::Other);

        // `a` is already running.
        let active_requests = HashMap::from([(a.into(), ())]);

        let mut pending_requests = BinaryHeap::new();
        pending_requests.push(queued(a, Priority::High, 0)); // same room as active
        pending_requests.push(queued(a, Priority::High, 1)); // and again
        pending_requests.push(queued(b, Priority::Low, 2)); // a different room

        let picked: Vec<_> = next_runnable(&mut pending_requests, &active_requests, 10)
            .into_iter()
            .map(|r| r.request.room_id)
            .collect();

        // Only `b` runs; both `a` requests stay queued (a is busy).
        assert_eq!(picked, [b]);
        assert_eq!(pending_requests.len(), 2);
    }

    /// Every handle for a room + priority shares one cancellation, so a caller
    /// dropping its handle can't cancel a run others are still waiting on.
    #[test]
    fn test_cancellation_is_shared_per_key() {
        let room_id = TestRoom::Default;
        let cancellations = Mutex::new(HashMap::new());
        let key = (room_id.into(), Priority::Normal, None);

        let (first_token, first_guard) = cancellation_for(&cancellations, key.clone());
        let (second_token, second_guard) = cancellation_for(&cancellations, key.clone());

        // One run, so one token for both callers.
        assert!(!first_token.is_cancelled());
        drop(first_guard);
        assert!(!first_token.is_cancelled());
        assert!(!second_token.is_cancelled());

        // The last handle to go cancels the run.
        drop(second_guard);
        assert!(first_token.is_cancelled());
        assert!(second_token.is_cancelled());

        // Once they're all gone the key is stale, so the next caller gets a
        // fresh token rather than an already-cancelled one.
        let (third_token, _third_guard) = cancellation_for(&cancellations, key);
        assert!(!third_token.is_cancelled());

        // A different priority for the same room is a different run.
        let other = (room_id.into(), Priority::High, None);
        let (other_token, other_guard) = cancellation_for(&cancellations, other);
        drop(other_guard);
        assert!(other_token.is_cancelled());
        assert!(!third_token.is_cancelled());
    }

    /// The first request for a room + priority opens a new run; a later one at
    /// the same key coalesces onto it (shares its waiter list); a different
    /// priority for the same room opens its own run.
    #[test]
    fn test_coalescing() {
        let a = TestRoom::Default;
        let mut waiters = HashMap::new();

        let completion = || tokio::sync::oneshot::channel().0;
        let normal = (a.into(), Priority::Normal, None);
        let high = (a.into(), Priority::High, None);

        // First request at (a, Normal): opens a new run.
        assert!(!try_coalesce(&mut waiters, &normal, completion()));
        assert_eq!(waiters[&normal].len(), 1);

        // Second request at the same key: coalesces onto it.
        assert!(try_coalesce(&mut waiters, &normal, completion()));
        assert_eq!(waiters[&normal].len(), 2);

        // Same room, different priority: a separate run, not a coalesce.
        assert!(!try_coalesce(&mut waiters, &high, completion()));
        assert_eq!(waiters.len(), 2);
        assert_eq!(waiters[&high].len(), 1);
    }

    /// A client whose room has a gap, then four items chunks of one event each:
    /// the last one is loaded with the room, the three others are reloaded from
    /// the store, one per pagination.
    ///
    /// The events are sent by the client's own user, so they're read, and no
    /// read receipt backfill paginates the room in the background.
    async fn client_with_stored_chunks(server: &MatrixMockServer) -> Client {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(user_id!("@example:localhost"));

        let mut updates = vec![Update::NewGapChunk {
            previous: None,
            new: ChunkIdentifier::new(0),
            next: None,
            gap: Gap { token: "prev_batch".to_owned() },
        }];
        for id in 1..=4 {
            updates.push(Update::NewItemsChunk {
                previous: Some(ChunkIdentifier::new(id - 1)),
                new: ChunkIdentifier::new(id),
                next: None,
            });
            updates.push(Update::PushItems {
                at: Position::new(ChunkIdentifier::new(id), 0),
                items: vec![
                    f.text_msg("stored")
                        .event_id(EventId::parse(format!("$stored{id}")).unwrap())
                        .into(),
                ],
            });
        }

        let store = Arc::new(MemoryStore::new());
        store
            .handle_linked_chunk_updates(LinkedChunkId::Room(room_id.into()), updates)
            .await
            .unwrap();

        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.with_enable_automatic_back_pagination(true).store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("hodor"))
                        .event_cache_store(store),
                )
            })
            .build()
            .await;
        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);

        client
    }

    /// Back-paginate the room until the limit, or anything else, ends the run.
    ///
    /// Returns why the run ended, and how many paginations it ran.
    async fn run_until_limit(
        client: &Client,
        limit: BackPaginationLimit,
    ) -> (BackPaginationStopReason, usize) {
        let paginations = Arc::new(AtomicUsize::new(0));
        let request = BackPaginationRequest {
            room_id: TestRoom::Default.into(),
            priority: Priority::Low,
            stop: Box::new({
                let paginations = paginations.clone();
                move |_| {
                    paginations.fetch_add(1, AtomicOrdering::SeqCst);
                    ControlFlow::Continue(())
                }
            }),
            batch_size: 30,
            limit,
            up_to: None,
        };
        let queue = client.event_cache().unwrap().back_pagination_queue().unwrap();
        let reason = queue.enqueue(request).unwrap().join().await.reason;

        (reason, paginations.load(AtomicOrdering::SeqCst))
    }

    /// With a `StoreAndNetwork` limit, reloading events from the store counts:
    /// the limit is reached before the network.
    #[async_test]
    async fn test_back_paginating_with_store_and_network_limit_counts_store_reloads() {
        let server = MatrixMockServer::new().await;
        let client = client_with_stored_chunks(&server).await;

        server
            .mock_room_messages()
            .match_from("prev_batch")
            .ok(RoomMessagesResponseTemplate::default())
            .never()
            .mount()
            .await;

        // Two of the three stored chunks get reloaded.
        assert_eq!(
            run_until_limit(&client, BackPaginationLimit::StoreAndNetwork(2)).await,
            (BackPaginationStopReason::LimitReached, 2)
        );
    }

    /// With a `NetworkOnly` limit, reloading events from the store doesn't
    /// count: the run goes past all the stored chunks, and only stops after
    /// as many network paginations as the limit.
    #[async_test]
    async fn test_back_paginating_with_network_only_limit_ignores_store_reloads() {
        let server = MatrixMockServer::new().await;
        let client = client_with_stored_chunks(&server).await;

        let f = EventFactory::new().room(TestRoom::Default).sender(user_id!("@example:localhost"));
        for (from, to) in [("prev_batch", "t1"), ("t1", "t2")] {
            server
                .mock_room_messages()
                .match_from(from)
                .ok(RoomMessagesResponseTemplate::default()
                    .events(vec![
                        f.text_msg("remote").event_id(EventId::parse(format!("${from}")).unwrap()),
                    ])
                    .end_token(to))
                .mock_once()
                .mount()
                .await;
        }
        server
            .mock_room_messages()
            .match_from("t2")
            .ok(RoomMessagesResponseTemplate::default())
            .never()
            .mount()
            .await;

        // The three stored chunks get reloaded, then two network paginations.
        assert_eq!(
            run_until_limit(&client, BackPaginationLimit::NetworkOnly(2)).await,
            (BackPaginationStopReason::LimitReached, 5)
        );
    }

    /// What someone missed comes by itself, also when they have read the newest
    /// messages on another device. A message that was deleted meanwhile goes.
    #[async_test]
    async fn test_a_gap_fills_by_itself() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());

        let known = JoinedRoomBuilder::new(room_id).add_timeline_event(message("$1"));
        server.sync_room(&client, known).await;

        let deletion = f.redaction(event_id!("$1")).event_id(event_id!("$3"));
        server
            .mock_room_messages()
            .match_from("missed")
            .ok(RoomMessagesResponseTemplate::default().end_token("before").events(vec![
                message("$4").into_raw_timeline(),
                deletion.into_raw_timeline(),
                message("$2").into_raw_timeline(),
                message("$1").into_raw_timeline(),
            ]))
            .mock_once()
            .mount()
            .await;
        let news = JoinedRoomBuilder::new(room_id)
            .set_timeline_limited()
            .set_timeline_prev_batch("missed")
            .add_timeline_event(message("$5"));
        server.sync_room(&client, news).await;

        let mut stored = Vec::new();
        for _ in 0..100 {
            stored = cache.stored_events(room_id).await.unwrap();
            if stored.len() == 5 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        stored.sort_by_key(|event| event.event_id().map(ToOwned::to_owned));
        let left = stored.iter().map(|event| {
            let event = event.raw().deserialize().unwrap();
            (event.event_id().as_str().to_owned(), event.is_redacted())
        });
        assert_eq!(
            left.collect::<Vec<_>>(),
            [("$1", true), ("$2", false), ("$3", false), ("$4", false), ("$5", false)]
                .map(|(id, gone)| (id.to_owned(), gone)),
        );
        // Nobody asks for more than what was missing.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    /// The gap is stored, and the deletion that came with it can't be: the disk is
    /// full at that moment. What was missed comes all the same. This server tells the
    /// deleted message once more as it was, and only this mode never believes that.
    #[cfg(feature = "post-quantum")]
    #[async_test]
    async fn test_a_gap_fills_when_a_deletion_beside_it_fails_once() {
        for good in 0..4 {
            a_gap_fills_when_one_write_fails(good).await;
        }
    }

    #[cfg(feature = "post-quantum")]
    async fn a_gap_fills_when_one_write_fails(good: usize) {
        let server = MatrixMockServer::new().await;
        let disk = matrix_sdk_base::event_cache::store::ControlledMemoryStore::new();
        let store = disk.clone();
        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.with_enable_automatic_back_pagination(true).store_config(
                    StoreConfig::new(CrossProcessLockConfig::multi_process("full"))
                        .event_cache_store(store),
                )
            })
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());

        let known = JoinedRoomBuilder::new(room_id).add_timeline_event(message("$1"));
        server.sync_room(&client, known).await;

        // In the post-quantum mode a server that leaves the deletion out changes
        // nothing any more. Without that mode the server's word counts, and an
        // honest one gives out what it has deleted without its words.
        let deleted = if cfg!(feature = "post-quantum") {
            message("$1").into_raw_timeline()
        } else {
            f.redacted(client.user_id().unwrap(), RedactedRoomMessageEventContent::new())
                .event_id(event_id!("$1"))
                .into_raw_timeline()
        };
        server
            .mock_room_messages()
            .match_from("missed")
            .ok(RoomMessagesResponseTemplate::default()
                .end_token("before")
                .events(vec![message("$2").into_raw_timeline(), deleted]))
            .mount()
            .await;
        disk.fail_one_write_after(Some(good));
        let news = || {
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("missed")
                .add_timeline_event(message("$4"))
                .add_timeline_event(
                    f.redaction(event_id!("$1")).event_id(event_id!("$3")),
                )
        };
        let taken_in = {
            let answer = server.mock_sync().ok(|answer| {
                answer.add_joined_room(news());
            });
            let _scope = answer.mount_as_scoped().await;
            client.sync_once(Default::default()).await.is_ok()
        };
        // The same comes again when it couldn't be taken in.
        if !taken_in {
            server.sync_room(&client, news()).await;
        }

        let mut stored = Vec::new();
        for _ in 0..200 {
            stored = cache.stored_events(room_id).await.unwrap();
            let gone = stored.iter().any(|event| event.raw().deserialize().unwrap().is_redacted());
            if stored.len() == 4 && gone {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        stored.sort_by_key(|event| event.event_id().map(ToOwned::to_owned));
        let left = stored.iter().map(|event| {
            let event = event.raw().deserialize().unwrap();
            (event.event_id().as_str().to_owned(), event.is_redacted())
        });
        assert_eq!(
            left.collect::<Vec<_>>(),
            [("$1", true), ("$2", false), ("$3", false), ("$4", false)]
                .map(|(id, gone)| (id.to_owned(), gone)),
            "after {good} good writes"
        );
    }

    /// A device that was away from a busy chat for long misses more than one run
    /// asks for. And what was said before its first message comes when it's asked
    /// for, piece by piece, down to the start.
    #[async_test]
    async fn test_a_large_gap_and_the_history_fill() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());
        // Each page has one message, and the last one ends with `after`.
        let pages = async |name: &str, count: usize, after: Option<&str>| {
            for page in 0..count {
                let is_last = page + 1 == count;
                let mut events =
                    vec![message(&format!("${name}{:02}", count - page)).into_raw_timeline()];
                events.extend(
                    after.filter(|_| is_last).map(|after| message(after).into_raw_timeline()),
                );
                let mut answer = RoomMessagesResponseTemplate::default().events(events);
                if !is_last {
                    answer = answer.end_token(&format!("{name}{}", page + 1));
                } else if after.is_some() {
                    // What was said before that is the history.
                    answer = answer.end_token("history0");
                }
                server
                    .mock_room_messages()
                    .match_from(&format!("{name}{page}"))
                    .ok(answer)
                    .mock_once()
                    .mount()
                    .await;
            }
        };
        let here = async || {
            let mut stored = cache.stored_events(room_id).await.unwrap();
            stored.sort_by_key(|event| event.event_id().map(ToOwned::to_owned));
            stored.len()
        };

        let known = JoinedRoomBuilder::new(room_id)
            .set_timeline_prev_batch("history0")
            .add_timeline_event(message("$known"));
        server.sync_room(&client, known).await;
        pages("missed", 25, Some("$known")).await;
        let news = JoinedRoomBuilder::new(room_id)
            .set_timeline_limited()
            .set_timeline_prev_batch("missed0")
            .add_timeline_event(message("$news"));
        server.sync_room(&client, news).await;
        for _ in 0..200 {
            if here().await == 27 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(here().await, 27);

        pages("history", 13, None).await;
        assert_eq!(cache.fetch_history(room_id).await.unwrap(), History::HasMore);
        assert_eq!(here().await, 37);
        assert_eq!(cache.fetch_history(room_id).await.unwrap(), History::Complete);
        assert_eq!(here().await, 40);
        // Nothing is missing any more, and nobody is asked.
        assert_eq!(cache.fetch_history(room_id).await.unwrap(), History::Complete);
    }

    /// The connection breaks while it asks for what is missing. It asks again.
    #[async_test]
    async fn test_a_gap_fills_after_a_failure() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());

        let known = JoinedRoomBuilder::new(room_id)
            .set_timeline_prev_batch("history")
            .add_timeline_event(message("$1"));
        server.sync_room(&client, known).await;
        // What nobody has asked for yet, before the first event, isn't missing.
        assert!(!cache.fill_gaps(room_id).await.unwrap());

        server.mock_room_messages().match_from("missed").error500().up_to_n_times(2).mount().await;
        server
            .mock_room_messages()
            .match_from("missed")
            .ok(RoomMessagesResponseTemplate::default()
                .end_token("before")
                .events(vec![message("$2").into_raw_timeline(), message("$1").into_raw_timeline()]))
            .mock_once()
            .mount()
            .await;
        let news = JoinedRoomBuilder::new(room_id)
            .set_timeline_limited()
            .set_timeline_prev_batch("missed")
            .add_timeline_event(message("$3"));
        server.sync_room(&client, news).await;
        assert!(cache.fill_gaps(room_id).await.unwrap());

        for _ in 0..100 {
            if !cache.fill_gaps(room_id).await.unwrap() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(cache.stored_events(room_id).await.unwrap().len(), 3);
        assert!(!cache.fill_gaps(room_id).await.unwrap());
    }

    /// Something is missing in two places of a chat. While the newer one fills,
    /// the older one is asked for again, and isn't given up because of it.
    #[async_test]
    async fn test_an_older_gap_fills_beside_a_newer_one() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());

        let known = JoinedRoomBuilder::new(room_id)
            .set_timeline_prev_batch("history")
            .add_timeline_event(message("$1"));
        server.sync_room(&client, known).await;

        server.mock_room_messages().match_from("older").error500().up_to_n_times(1).mount().await;
        // The end of the newer page is where the older gap begins.
        let pages = [
            ("older", ["$2", "$1"], 0),
            ("newer", ["$4", "$3"], 400),
            ("before", ["$2", "$1"], 0),
        ];
        for (from, ids, wait) in pages {
            let events = ids.map(|id| message(id).into_raw_timeline().json().to_owned());
            let page = serde_json::json!({
                "start": "unused",
                "end": "before",
                "chunk": events,
            });
            let answer = wiremock::ResponseTemplate::new(200)
                .set_body_json(page)
                .set_delay(std::time::Duration::from_millis(wait));
            server.mock_room_messages().match_from(from).respond_with(answer).mount().await;
        }
        for (prev_batch, id) in [("older", "$3"), ("newer", "$5")] {
            let news = JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch(prev_batch)
                .add_timeline_event(message(id));
            server.sync_room(&client, news).await;
            assert!(cache.has_gaps(room_id).await.unwrap());
            // The first one has failed by then, and is asked for again soon.
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }

        for _ in 0..500 {
            if cache.stored_events(room_id).await.unwrap().len() == 5 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(cache.stored_events(room_id).await.unwrap().len(), 5);
    }

    /// The server leaves out what somebody wrote whom the user has blocked. A
    /// page can be empty then, and what is missing comes after it.
    #[async_test]
    async fn test_a_gap_fills_behind_an_empty_page() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;
        let cache = client.event_cache().unwrap();
        let room_id: &RoomId = TestRoom::Default.into();
        let f = EventFactory::new().room(room_id).sender(client.user_id().unwrap());
        let message = |id: &str| f.text_msg(id).event_id(&EventId::parse(id).unwrap());

        let known = JoinedRoomBuilder::new(room_id)
            .set_timeline_prev_batch("history")
            .add_timeline_event(message("$1"));
        server.sync_room(&client, known).await;

        server
            .mock_room_messages()
            .match_from("missed")
            .ok(RoomMessagesResponseTemplate::default().end_token("blocked"))
            .mock_once()
            .mount()
            .await;
        server
            .mock_room_messages()
            .match_from("blocked")
            .ok(RoomMessagesResponseTemplate::default()
                .end_token("before")
                .events(vec![message("$2").into_raw_timeline(), message("$1").into_raw_timeline()]))
            .mock_once()
            .mount()
            .await;
        let news = JoinedRoomBuilder::new(room_id)
            .set_timeline_limited()
            .set_timeline_prev_batch("missed")
            .add_timeline_event(message("$3"));
        server.sync_room(&client, news).await;
        cache.fill_gaps(room_id).await.unwrap();

        for _ in 0..100 {
            if cache.stored_events(room_id).await.unwrap().len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(cache.stored_events(room_id).await.unwrap().len(), 3);
    }
}
