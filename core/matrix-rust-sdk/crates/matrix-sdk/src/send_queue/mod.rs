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

//! A send queue facility to serializing queuing and sending of messages.
//!
//! # [`Room`] send queue
//!
//! Each room gets its own [`RoomSendQueue`], that's available by calling
//! [`Room::send_queue()`]. The first time this method is called, it will spawn
//! a background task that's used to actually send events, in the order they
//! were passed from calls to [`RoomSendQueue::send()`].
//!
//! This queue tries to simplify error management around sending events, using
//! [`RoomSendQueue::send`] or [`RoomSendQueue::send_raw`]: by default, it will retry to send the
//! same event a few times, before automatically disabling itself, and emitting
//! a notification that can be listened to with the global send queue (see
//! paragraph below) or using [`RoomSendQueue::subscribe()`].
//!
//! Requests are sent in the order they were queued. A request that failed with
//! an unrecoverable error is marked as "wedged", and stays until it's retried
//! (with [`SendHandle::unwedge`]) or removed (with [`SendHandle::abort`]).
//! Unlike in the upstream SDK, the requests after it are sent all the same.
//!
//! It is possible to control whether a single room is enabled using
//! [`RoomSendQueue::set_enabled()`].
//!
//! # Global [`SendQueue`] object
//!
//! The [`Client::send_queue()`] method returns an API object allowing to
//! control all the room send queues:
//!
//! - enable/disable them all at once with [`SendQueue::set_enabled()`].
//! - get notifications about send errors with [`SendQueue::subscribe_errors`].
//! - reload all unsent events that had been persisted in storage using
//!   [`SendQueue::respawn_tasks_for_rooms_with_unsent_requests()`]. It is
//!   recommended to call this method during initialization of a client,
//!   otherwise persisted unsent events will only be re-sent after the send
//!   queue for the given room has been reopened for the first time.
//!
//! # Send handle
//!
//! Just after queuing a request to send something, a [`SendHandle`] is
//! returned, allowing manipulating the inflight request.
//!
//! For a send handle for an event, it's possible to edit the event / abort
//! sending it. If it was still in the queue (i.e. not sent yet, or not being
//! sent), then such an action would happen locally (i.e. in the database).
//! Otherwise, it is "too late": the background task may be sending
//! the event already, or has sent it; in that case, the edit/aborting must
//! happen as an actual event materializing this, on the server. To accomplish
//! this, the send queue may send such an event, using the dependency system
//! described below.
//!
//! # Dependency system
//!
//! The send queue includes a simple dependency system, where a
//! [`QueuedRequest`] can have zero or more dependents in the form of
//! [`DependentQueuedRequest`]. A dependent queued request can have at most one
//! depended-upon (parent) queued request.
//!
//! This allows implementing deferred edits/redacts, as hinted to in the
//! previous section.
//!
//! ## Media upload
//!
//! This dependency system also allows uploading medias, since the media's
//! *content* must be uploaded before we send the media *event* that describes
//! it.
//!
//! In the simplest case, that is, a media file and its event must be sent (i.e.
//! no thumbnails):
//!
//! - The file's content is immediately cached in the
//!   [`matrix_sdk_base::event_cache::store::EventCacheStore`], using an MXC ID
//!   that is temporary and designates a local URI without any possible doubt.
//! - An initial media event is created and uses this temporary MXC ID, and
//!   propagated as a local echo for an event.
//! - A [`QueuedRequest`] is pushed to upload the file's media
//!   ([`QueuedRequestKind::MediaUpload`]).
//! - A [`DependentQueuedRequest`] is pushed to finish the upload
//!   ([`DependentQueuedRequestKind::FinishUpload`]).
//!
//! What is expected to happen, if all goes well, is the following:
//!
//! - the media is uploaded to the media homeserver, which returns the final MXC
//!   ID.
//! - when marking the upload request as sent, the MXC ID is injected (as a
//!   [`matrix_sdk_base::store::SentRequestKey`]) into the dependent request
//!   [`DependentQueuedRequestKind::FinishUpload`] created in the last step
//!   above.
//! - next time the send queue handles dependent queries, it'll see this one is
//!   ready to be sent, and it will transform it into an event queued request
//!   ([`QueuedRequestKind::Event`]), with the event created in the local echo
//!   before, updated with the MXC ID returned from the server.
//! - this updated local echo is also propagated as an edit of the local echo to
//!   observers, who get the final version with the final MXC IDs at this point
//!   too.
//! - then the event is sent normally, as any event sent with the send queue.
//!
//! When there is a thumbnail, things behave similarly, with some tweaks:
//!
//! - the thumbnail's content is also stored into the cache store immediately,
//! - the thumbnail is sent first as an [`QueuedRequestKind::MediaUpload`]
//!   request,
//! - the file upload is pushed as a dependent request of kind
//!   [`DependentQueuedRequestKind::UploadFileOrThumbnail`] (this variant keeps
//!   the file's key used to look it up in the cache store).
//! - the media event is then sent as a dependent request as described in the
//!   previous section.
//!
//! What's expected to happen is thus the following:
//!
//! - After the thumbnail has been uploaded, the dependent query will retrieve
//!   the final MXC ID returned by the homeserver for the thumbnail, and store
//!   it into the [`QueuedRequestKind::MediaUpload`]'s `thumbnail_source` field,
//!   allowing to remember the thumbnail MXC ID when it's time to finish the
//!   upload later.
//! - The dependent request is morphed into another
//!   [`QueuedRequestKind::MediaUpload`], for the file itself.
//!
//! The rest of the process is then similar to that of uploading a file without
//! a thumbnail. The only difference is that there's a thumbnail source (MXC ID)
//! remembered and fixed up into the media event, just before sending it.

use std::{
    collections::{BTreeMap, HashMap},
    future::IntoFuture,
    str::FromStr as _,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use eyeball::SharedObservable;
#[cfg(feature = "e2e-encryption")]
use matrix_sdk_base::crypto::{OlmError, SessionRecipientCollectionError};
#[cfg(feature = "unstable-msc4274")]
use matrix_sdk_base::store::FinishGalleryItemInfo;
use matrix_sdk_base::{
    RoomState, StoreError,
    cross_process_lock::CrossProcessLockError,
    deserialized_responses::{EncryptionInfo, TimelineEvent},
    event_cache::store::EventCacheStoreError,
    media::{MediaRequestParameters, store::MediaStoreError},
    store::{
        ChildTransactionId, DependentQueuedRequest, DependentQueuedRequestKind, DynStateStore,
        FinishUploadThumbnailInfo, QueueWedgeError, QueuedRequest, QueuedRequestKind,
        SentMediaInfo, SentRequestKey, SerializableEventContent,
    },
    task_monitor::BackgroundTaskHandle,
};
use matrix_sdk_common::{boxed_into_future, locks::Mutex as SyncMutex, timeout::timeout};
use mime::Mime;
#[cfg(feature = "unstable-msc4354")]
use ruma::events::sticky::StickyDurationMs;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedTransactionId, RoomId,
    TransactionId, UInt, UserId,
    api::error::{DeserializationError, ErrorKind, FromHttpResponseError},
    events::{
        AnyMessageLikeEventContent, Mentions, MessageLikeEventContent as _, TimelineEventType,
        reaction::ReactionEventContent,
        relation::Annotation,
        room::{
            MediaSource,
            message::{FormattedBody, RoomMessageEventContent},
        },
    },
    serde::Raw,
    time::Instant,
};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard, broadcast, oneshot};
use tracing::{debug, error, info, instrument, trace, warn};

#[cfg(feature = "unstable-msc4354")]
use crate::utils::sticky_duration_ms;
use crate::{
    Client, Media, Room, SessionChange, TransmissionProgress,
    client::WeakClient,
    config::RequestConfig,
    error::{HttpError, RetryKind},
    room::{WeakRoom, edit::EditedContent},
};

mod progress;
mod upload;

pub use progress::AbstractProgress;

/// How long to wait before retrying, when loading the next request to send
/// failed against the state store.
const STORE_ERROR_BACKOFF: Duration = Duration::from_millis(250);

/// A client-wide send queue, for all the rooms known by a client.
pub struct SendQueue {
    client: Client,
}

#[cfg(not(tarpaulin_include))]
impl std::fmt::Debug for SendQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendQueue").finish_non_exhaustive()
    }
}

impl SendQueue {
    pub(super) fn new(client: Client) -> Self {
        Self { client }
    }

    /// Reload all the rooms which had unsent requests, and respawn tasks for
    /// those rooms.
    pub async fn respawn_tasks_for_rooms_with_unsent_requests(&self) {
        if !self.is_enabled() {
            return;
        }

        let room_ids =
            self.client.state_store().load_rooms_with_unsent_requests().await.unwrap_or_else(
                |err| {
                    warn!("error when loading rooms with unsent requests: {err}");
                    Vec::new()
                },
            );

        // Getting the [`RoomSendQueue`] is sufficient to spawn the task if
        // needs be.
        for room_id in room_ids {
            if let Some(room) = self.client.get_room(&room_id) {
                let _ = self.for_room(room);
            }
        }
    }

    /// The same for rooms where only a change waits, whose message is sent
    /// already: the list above doesn't have them, because the store can't tell
    /// for which rooms something like that waits. For once at the start.
    ///
    /// Not part of the upstream SDK.
    pub async fn respawn_tasks_for_rooms_with_waiting_changes(&self) {
        if !self.is_enabled() {
            return;
        }

        for room in self.client.joined_rooms() {
            let waiting =
                self.client.state_store().load_dependent_queued_requests(room.room_id()).await;
            if waiting.is_ok_and(|waiting| !waiting.is_empty()) {
                let _ = self.for_room(room);
            }
        }
    }

    /// Watches for the session getting a working access token again and
    /// unwedges the requests that were wedged because it didn't have one.
    async fn session_change_task(client: WeakClient) {
        let Some(strong_client) = client.get() else { return };
        let mut session_changes = strong_client.subscribe_to_session_changes();
        // Don't keep the client alive just by listening.
        drop(strong_client);

        loop {
            match session_changes.recv().await {
                Ok(SessionChange::TokensRefreshed) => {
                    let Some(client) = client.get() else { break };
                    client.send_queue().unwedge_requests(&is_expired_token).await;
                }

                Ok(SessionChange::UnknownToken(_)) => {}

                // A missed `TokensRefreshed` would leave requests wedged for
                // good, while a spurious unwedge only costs a retry that gets
                // wedged again.
                Err(broadcast::error::RecvError::Lagged(num)) => {
                    warn!(num, "missed some session changes, unwedging just in case");
                    let Some(client) = client.get() else { break };
                    client.send_queue().unwedge_requests(&is_expired_token).await;
                }

                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    /// Not part of the upstream SDK: try again what couldn't be sent for one of
    /// these reasons, [`NO_KEYS`] or what a send guard said.
    pub async fn try_again(&self, reasons: &[&str]) {
        self.unwedge_requests(&|error| {
            matches!(error, QueueWedgeError::GenericApiError { msg } if reasons.contains(&msg.as_str()))
        })
        .await;
    }

    /// Not part of the upstream SDK: this device is verified now, so what it
    /// couldn't send for want of that goes.
    pub async fn try_again_as_verified(&self) {
        self.unwedge_requests(&|error| {
            matches!(error, QueueWedgeError::CrossVerificationRequired)
        })
        .await;
    }

    /// Not part of the upstream SDK: the user has signed in again on this device.
    /// That makes another client, which hears of no refreshed token.
    pub async fn try_again_as_signed_in(&self) {
        self.unwedge_requests(&is_expired_token).await;
    }

    /// Not part of the upstream SDK: the connection is back. What waits for a
    /// sent message, to change it or to take it back, doesn't wait any longer.
    pub fn look_at_changes_now(&self) {
        for room in self.data().rooms.read().unwrap().values() {
            *room.inner.queue.changes_wait.lock() = None;
            room.inner.notifier.notify_one();
        }
    }

    /// Not part of the upstream SDK: since when the server can have this message,
    /// because its answer to the first try got lost. In milliseconds since 1970,
    /// by the clock of this device, or zero if that isn't known.
    pub async fn tried_at(&self, message: &TransactionId) -> Option<u64> {
        let store = self.client.state_store();
        let at = store.get_custom_value(&tried_key(message)).await.ok().flatten()?;
        Some(std::str::from_utf8(&at).ok().and_then(|at| at.parse().ok()).unwrap_or(0))
    }

    /// Not part of the upstream SDK: whatever ends the next lines, a crash too,
    /// the server may have this message then. Until this is noted an edit
    /// changes what is saved here.
    ///
    /// Returns something if that is news.
    pub(crate) async fn note_try(&self, message: &TransactionId) -> Option<NotedTry> {
        let noted = NotedTry { client: self.client.clone(), message: message.to_owned() };
        note_try(self.client.state_store(), message, true).await.then_some(noted)
    }

    /// Unwedge every request that was wedged for one kind of reason, in every
    /// room that has unsent requests.
    async fn unwedge_requests(&self, kind: Kind<'_>) {
        let room_ids = match self.client.state_store().load_rooms_with_unsent_requests().await {
            Ok(room_ids) => room_ids,
            Err(err) => {
                warn!("error when loading rooms with unsent requests: {err}");
                return;
            }
        };

        for room_id in room_ids {
            let Some(room) = self.client.get_room(&room_id) else { continue };
            self.for_room(room).unwedge_requests(kind).await;
        }
    }

    /// Tiny helper to get the send queue's global context from the [`Client`].
    #[inline(always)]
    fn data(&self) -> &SendQueueData {
        &self.client.inner.send_queue_data
    }

    /// Get or create a new send queue for a given room, and insert it into our
    /// memoized rooms mapping.
    pub(crate) fn for_room(&self, room: Room) -> RoomSendQueue {
        let data = self.data();

        data.session_change_task.get_or_init(|| {
            let client = self.client.downgrade();
            self.client
                .task_monitor()
                .spawn_infinite_task("send_queue_session_change", Self::session_change_task(client))
                .abort_on_drop()
        });

        let mut map = data.rooms.write().unwrap();

        let room_id = room.room_id();
        if let Some(room_q) = map.get(room_id).cloned() {
            return room_q;
        }

        let owned_room_id = room_id.to_owned();
        let room_q = RoomSendQueue::new(
            self.is_enabled(),
            data.global_update_sender.clone(),
            data.error_sender.clone(),
            data.is_dropping.clone(),
            &self.client,
            owned_room_id.clone(),
            data.report_media_upload_progress.clone(),
        );

        map.insert(owned_room_id, room_q.clone());

        room_q
    }

    /// Enable or disable the send queue for the entire client, i.e. all rooms.
    ///
    /// If we're disabling the queue, and requests were being sent, they're not
    /// aborted, and will continue until a status resolves (error responses will
    /// keep the events in the buffer of events to send later). The disablement
    /// will happen before the next request is sent.
    ///
    /// This may wake up background tasks and resume sending of requests in the
    /// background.
    pub async fn set_enabled(&self, enabled: bool) {
        debug!(?enabled, "setting global send queue enablement");

        self.data().globally_enabled.store(enabled, Ordering::SeqCst);

        // Wake up individual rooms we already know about.
        for room in self.data().rooms.read().unwrap().values() {
            room.set_enabled(enabled);
        }

        // Reload some extra rooms that might not have been awaken yet, but
        // could have requests from previous sessions.
        self.respawn_tasks_for_rooms_with_unsent_requests().await;
    }

    /// Returns whether the send queue is enabled, at a client-wide granularity.
    pub fn is_enabled(&self) -> bool {
        self.data().globally_enabled.load(Ordering::SeqCst)
    }

    /// Enable or disable progress reporting for media uploads.
    pub fn enable_upload_progress(&self, enabled: bool) {
        self.data().report_media_upload_progress.store(enabled, Ordering::SeqCst);
    }

    /// Subscribe to all updates for all rooms.
    ///
    /// Use [`RoomSendQueue::subscribe`] to subscribe to update for a
    /// _specific room_.
    pub fn subscribe(&self) -> broadcast::Receiver<SendQueueUpdate> {
        self.data().global_update_sender.subscribe()
    }

    /// Not part of the upstream SDK: each message whose file begins to go out
    /// now, once for each part of it. Nothing of its progress.
    pub fn files_on_their_way(&self) -> broadcast::Receiver<OwnedTransactionId> {
        self.data().files_sender.subscribe()
    }

    /// Get local echoes from all room send queues.
    pub async fn local_echoes(
        &self,
    ) -> Result<BTreeMap<OwnedRoomId, Vec<LocalEcho>>, RoomSendQueueError> {
        let room_ids =
            self.client.state_store().load_rooms_with_unsent_requests().await.unwrap_or_else(
                |err| {
                    warn!("error when loading rooms with unsent requests: {err}");
                    Vec::new()
                },
            );

        let mut local_echoes: BTreeMap<OwnedRoomId, Vec<LocalEcho>> = BTreeMap::new();

        for room_id in room_ids {
            if let Some(room) = self.client.get_room(&room_id) {
                let queue = self.for_room(room);
                local_echoes
                    .insert(room_id.to_owned(), queue.inner.queue.local_echoes(&queue).await?);
            }
        }

        Ok(local_echoes)
    }

    /// A subscriber to the enablement status (enabled or disabled) of the send
    /// queue, along with useful errors.
    pub fn subscribe_errors(&self) -> broadcast::Receiver<SendQueueRoomError> {
        self.data().error_sender.subscribe()
    }
}

/// Metadata about a thumbnail needed when pushing media uploads to the send
/// queue.
#[derive(Clone, Debug)]
struct QueueThumbnailInfo {
    /// Metadata about the thumbnail needed when finishing a media upload.
    finish_upload_thumbnail_info: FinishUploadThumbnailInfo,

    /// The parameters for the request to retrieve the thumbnail data.
    media_request_parameters: MediaRequestParameters,

    /// The thumbnail's mime type.
    content_type: Mime,

    /// The thumbnail's file size in bytes.
    file_size: usize,
}

/// A specific room's send queue ran into an error.
#[derive(Clone, Debug)]
pub struct SendQueueRoomError {
    /// For which room is the send queue failing?
    pub room_id: OwnedRoomId,

    /// The error the room has ran into, when trying to send a request.
    pub error: Arc<crate::Error>,

    /// Whether the error is considered recoverable or not.
    ///
    /// An error that's recoverable will disable the room's send queue, while an
    /// unrecoverable error will be parked, until it's retried or aborted.
    pub is_recoverable: bool,
}

impl Client {
    /// Returns a [`SendQueue`] that handles sending, retrying and not
    /// forgetting about requests that are to be sent.
    pub fn send_queue(&self) -> SendQueue {
        SendQueue::new(self.clone())
    }
}

pub(super) struct SendQueueData {
    /// Mapping of room to their unique send queue.
    rooms: RwLock<BTreeMap<OwnedRoomId, RoomSendQueue>>,

    /// Is the whole mechanism enabled or disabled?
    ///
    /// This is only kept in memory to initialize new room queues with an
    /// initial enablement state.
    globally_enabled: AtomicBool,

    /// Global sender to send [`SendQueueUpdate`].
    ///
    /// See [`SendQueue::subscribe`].
    global_update_sender: broadcast::Sender<SendQueueUpdate>,

    /// See [`SendQueue::files_on_their_way`].
    files_sender: broadcast::Sender<OwnedTransactionId>,

    /// Global error updates for the send queue.
    error_sender: broadcast::Sender<SendQueueRoomError>,

    /// Are we currently dropping the Client?
    is_dropping: Arc<AtomicBool>,

    /// Will media upload progress be reported via send queue updates?
    report_media_upload_progress: Arc<AtomicBool>,

    /// Task watching for the session getting a working access token again.
    session_change_task: OnceLock<BackgroundTaskHandle>,
}

impl SendQueueData {
    /// Create the data for a send queue, in the given enabled state.
    pub fn new(globally_enabled: bool) -> Self {
        // Not as in the upstream SDK, where it's 32: many messages can fail at once.
        let (global_update_sender, _) = broadcast::channel(512);
        let (error_sender, _) = broadcast::channel(32);
        let (files_sender, _) = broadcast::channel(512);

        Self {
            rooms: Default::default(),
            globally_enabled: AtomicBool::new(globally_enabled),
            global_update_sender,
            files_sender,
            error_sender,
            is_dropping: Arc::new(false.into()),
            report_media_upload_progress: Arc::new(false.into()),
            session_change_task: OnceLock::new(),
        }
    }
}

/// For how long an upload may stand still.
///
/// A part of the file can be on its way below us, in the buffers of the
/// system, so this is longer than it takes to notice a dead connection.
const UPLOAD_SILENCE: Duration = Duration::from_secs(120);

/// For how long the server may take to give back a message that is edited.
const MESSAGE_WITHIN: Duration = Duration::from_secs(5);

/// How long to wait before it's asked again.
const CHANGES_WAIT: Duration = Duration::from_secs(30);

/// Wait for an upload as long as it gets on. A connection can die without a
/// word, and the file would hold up everything after it.
async fn while_it_moves<T>(
    progress: SharedObservable<TransmissionProgress>,
    upload: impl IntoFuture<Output = crate::Result<T>>,
) -> crate::Result<T> {
    let mut steps = progress.subscribe();
    let mut upload = std::pin::pin!(upload.into_future());
    loop {
        tokio::select! {
            sent = &mut upload => return sent,
            step = timeout(steps.next(), UPLOAD_SILENCE) => match step {
                Ok(Some(_)) => (),
                Ok(None) => return upload.await,
                // Recoverable: it's tried again when the queue goes on.
                Err(_) => return Err(crate::Error::ConcurrentRequestFailed),
            },
        }
    }
}

/// What a send guard says when it couldn't find out whether the message may go,
/// and the next try can be different. The message waits then.
pub const TRY_AGAIN: &str = "try_again";

/// Why a message isn't sent when nobody in the room has a device that could
/// open it.
pub const NO_KEYS: &str = "no_keys";

/// Which wedged requests are meant.
type Kind<'a> = &'a (dyn Fn(&QueueWedgeError) -> bool + Send + Sync);

/// What the send guard says, with the name of the event behind it, when the
/// server took the message long ago and only its answer got lost.
pub const IS_THERE: &str = "is_there ";

fn is_there_as(error: &crate::Error) -> Option<OwnedEventId> {
    let crate::Error::SendQueueWedgeError(error) = error else { return None };
    let QueueWedgeError::GenericApiError { msg } = &**error else { return None };
    msg.strip_prefix(IS_THERE)?.try_into().ok()
}

/// Why an event that was cancelled couldn't be taken back yet.
const NOT_TAKEN_BACK: &str = "not_taken_back";

fn is_not_taken_back(error: &QueueWedgeError) -> bool {
    matches!(error, QueueWedgeError::GenericApiError { msg } if msg == NOT_TAKEN_BACK)
}

fn is_expired_token(error: &QueueWedgeError) -> bool {
    matches!(error, QueueWedgeError::ExpiredAccessToken)
}

/// Whether something couldn't be stored, because there was no room for it. The
/// store's own error is below several others that hide its type, and the send
/// guard only gives a reason.
fn is_full_disk(error: &crate::Error) -> bool {
    let words = error.to_string();
    ["disk is full", "No space left", "disk_full"].iter().any(|full| words.contains(full))
}

/// Whether the server takes nothing from anybody now, because its own disk is
/// nearly full. Files it refuses earlier, and those don't hold up the messages
/// after them. Not when it's only that this user keeps too much there: that
/// takes weeks to pass.
fn is_full_server(error: &crate::Error) -> bool {
    let words = error.to_string();
    words.contains("M_RESOURCE_LIMIT_EXCEEDED") && words.contains("server has no room right now")
}

/// Whether what answered with "fine" isn't a Matrix server: a Wi-Fi with a
/// sign-in page of its own, or a proxy whose server is away, answers every
/// request with a page. The same request goes well once that's over.
fn is_from_elsewhere(error: &HttpError) -> bool {
    let HttpError::Api(error) = error else { return false };
    matches!(
        &**error,
        FromHttpResponseError::Deserialization(DeserializationError::Json(error))
            if error.is_syntax() || error.is_eof()
    )
}

/// Whether the same request can succeed later, without anyone's help.
fn is_recoverable(error: &crate::Error) -> bool {
    match error {
        error if is_full_server(error) => true,

        crate::Error::Http(http_err) => {
            // All transient errors are recoverable.
            matches!(http_err.retry_kind(), RetryKind::Transient { .. } | RetryKind::NetworkFailure)
                || is_from_elsewhere(http_err)
        }

        // `ConcurrentRequestFailed` typically happens because
        // of an HTTP failure; since we don't get the underlying
        // error, be lax and consider it recoverable, and let
        // observers decide to retry it or not. At some point
        // we'll get the actual underlying error.
        crate::Error::ConcurrentRequestFailed => true,

        // Not part of the upstream SDK: a full disk has room
        // again later, and nobody has to look at the message
        // for that.
        error if is_full_disk(error) => true,

        // The send guard had to ask the server first, and the
        // server didn't answer or had too much to do.
        crate::Error::SendQueueWedgeError(error) => matches!(
            &**error,
            QueueWedgeError::GenericApiError { msg } if msg == TRY_AGAIN
        ),

        // As of 2024-06-27, all other error types are
        // considered unrecoverable.
        _ => false,
    }
}

/// An upload of more bytes than this gets a new access token first.
const TAKES_A_WHILE: usize = 2 * 1024 * 1024;

/// How long redacting a cancelled event may take. The queue's store waits for
/// it, and with it whatever is written meanwhile. It's tried again later.
const REDACTS_WITHIN: Duration = Duration::from_secs(5);

/// Redacts an event that the server says is ours, if it is.
///
/// The server can name any event in its answer, and a redaction is signed: so
/// look at what it is before.
async fn redact_own_event(
    room: &Room,
    event_id: &EventId,
    content: &Raw<AnyMessageLikeEventContent>,
    reason: Option<&str>,
    transaction_id: Option<OwnedTransactionId>,
) -> Result<(), crate::Error> {
    let config = RequestConfig::new().disable_retry();
    let event = room.event(event_id, Some(config)).await?;

    if is_what_was_sent(room, &event, content)? {
        // This device may not have it under that ID yet.
        #[cfg(feature = "post-quantum")]
        let signed = room.sign_deletion_of(event_id, &event).await;
        #[cfg(not(feature = "post-quantum"))]
        let signed = None::<String>;
        room.redact(event_id, reason.or(signed.as_deref()), transaction_id).await?;
    } else {
        debug!(%event_id, "the server doesn't have the cancelled event");
    }

    Ok(())
}

/// Whether this event of the server is the one that this device sent.
fn is_what_was_sent(
    room: &Room,
    event: &TimelineEvent,
    content: &Raw<AnyMessageLikeEventContent>,
) -> Result<bool, crate::Error> {
    let there = event.raw().get_field::<serde_json::Value>("content").ok().flatten();
    let ours = content.deserialize_as_unchecked()?;
    let same = there.is_some_and(|there| says_the_same(&there, &ours));
    Ok(same && event.sender().as_deref() == Some(room.own_user_id()))
}

fn says_the_same(there: &serde_json::Value, ours: &serde_json::Value) -> bool {
    // What the app adds can be another thing in each try: that it goes out late, or a
    // new name. The server can have taken the first one, and its answer got lost.
    match (there, ours) {
        (serde_json::Value::Object(there), serde_json::Value::Object(ours)) => ours
            .iter()
            .filter(|(key, _)| !key.starts_with("io.github.orion2809."))
            .all(|(key, value)| there.get(key) == Some(value)),
        _ => false,
    }
}

/// The server names the event that it made of a message. Before an edit or a
/// reaction that waited for that goes out under the name: it can be the name of
/// another one, and everybody would see that one changed. `None` if it can't be
/// said right now.
async fn is_the_one_sent(room: &Room, parent: &SentRequestKey, waits: bool) -> Option<bool> {
    let SentRequestKey::Event { event_id, event: content, .. } = parent else {
        return Some(true);
    };
    let here = match room.client().event_cache() {
        Some(event_cache) => match event_cache.room(room.room_id()).await {
            Ok((cache, _handles)) => cache.find_event(event_id).await.ok().flatten(),
            Err(_) => None,
        },
        None => None,
    };
    let event = match here {
        Some(event) => event,
        None if waits => return None,
        None => match timeout(room.event(event_id, None), MESSAGE_WITHIN).await {
            Ok(Ok(event)) => event,
            Ok(Err(error)) if !is_recoverable(&error) => {
                // Nothing is there that could be changed.
                debug!("the server doesn't have what it says it took: {error}");
                return Some(true);
            }
            _ => return None,
        },
    };
    // What was changed since, or deleted, isn't the same any more.
    match is_what_was_sent(room, &event, content) {
        Ok(is_it) => Some(is_it),
        Err(error) => {
            warn!("couldn't compare what was sent: {error}");
            Some(false)
        }
    }
}

/// See [`SendQueue::note_try`].
pub(crate) struct NotedTry {
    client: Client,
    message: OwnedTransactionId,
}

impl NotedTry {
    /// The note goes if the server certainly didn't get the message.
    pub(crate) async fn ended_with(self, error: &crate::Error) {
        if !may_have_arrived(error) {
            note_try(self.client.state_store(), &self.message, false).await;
        }
    }
}

/// Notes that a request is about to be sent, or that the server certainly
/// didn't get it. Returns whether that is news.
///
/// Not part of the upstream SDK, which has no word for "nobody knows".
async fn note_try(store: &DynStateStore, transaction_id: &TransactionId, tried: bool) -> bool {
    if !cfg!(feature = "post-quantum") {
        return false;
    }
    let key = tried_key(transaction_id);
    let before = if tried {
        match store.get_custom_value(&key).await {
            // The first one counts.
            Ok(None) => {
                let now: u64 = MilliSecondsSinceUnixEpoch::now().get().into();
                store.set_custom_value(&key, now.to_string().into_bytes()).await
            }
            before => before,
        }
    } else {
        store.remove_custom_value(&key).await
    };
    match before {
        Ok(before) => before.is_some() != tried,
        Err(err) => {
            warn!("couldn't note that a request is tried: {err}");
            false
        }
    }
}

fn tried_key(transaction_id: &TransactionId) -> Vec<u8> {
    format!("nacre.tried.{transaction_id}").into_bytes()
}

/// Whether the server can have what was sent, though it ended with this error.
fn may_have_arrived(error: &crate::Error) -> bool {
    match error {
        crate::Error::Http(error) => match &**error {
            HttpError::Reqwest(error) => !error.is_connect(),
            // What refuses a request with words of its own didn't take it. An error in the middle
            // of it is something else.
            error => error.as_client_api_error().is_none_or(|answer| {
                answer.error_kind().is_none() || answer.status_code.is_server_error()
            }),
        },
        _ => false,
    }
}

impl SendQueueData {
    /// Mark the whole send queue as shutting down, then wake up all the room
    /// queues so they're stopped too.
    pub(crate) fn end(&self) {
        self.is_dropping.store(true, Ordering::SeqCst);
        for room in self.rooms.read().unwrap().values() {
            room.inner.notifier.notify_one();
        }
    }
}

impl Drop for SendQueueData {
    fn drop(&mut self) {
        debug!("globally dropping the send queue");
        self.end();
    }
}

impl Room {
    /// Returns the [`RoomSendQueue`] for this specific room.
    pub fn send_queue(&self) -> RoomSendQueue {
        self.client.send_queue().for_room(self.clone())
    }
}

/// A per-room send queue.
///
/// This is cheap to clone.
#[derive(Clone)]
pub struct RoomSendQueue {
    inner: Arc<RoomSendQueueInner>,
}

#[cfg(not(tarpaulin_include))]
impl std::fmt::Debug for RoomSendQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomSendQueue").finish_non_exhaustive()
    }
}

impl RoomSendQueue {
    fn new(
        globally_enabled: bool,
        global_update_sender: broadcast::Sender<SendQueueUpdate>,
        global_error_sender: broadcast::Sender<SendQueueRoomError>,
        is_dropping: Arc<AtomicBool>,
        client: &Client,
        room_id: OwnedRoomId,
        report_media_upload_progress: Arc<AtomicBool>,
    ) -> Self {
        // Many can fail at once, and one that is missed says “sending” for ever.
        let (update_sender, _) = broadcast::channel(512);

        let queue = QueueStorage::new(client.downgrade(), room_id.clone());
        let notifier = Arc::new(Bells::default());

        let weak_room = WeakRoom::new(client.downgrade(), room_id);
        let locally_enabled = Arc::new(AtomicBool::new(globally_enabled));

        let tasks = [("send_queue", Lane::Rest), ("send_queue_files", Lane::Files)];
        let tasks = tasks.map(|(name, lane)| {
            client.task_monitor().spawn_infinite_task(
                name,
                Self::sending_task(
                    lane,
                    weak_room.clone(),
                    queue.clone(),
                    notifier.clone(),
                    global_update_sender.clone(),
                    update_sender.clone(),
                    locally_enabled.clone(),
                    global_error_sender.clone(),
                    is_dropping.clone(),
                    report_media_upload_progress.clone(),
                ),
            )
        });

        Self {
            inner: Arc::new(RoomSendQueueInner {
                room: weak_room,
                global_update_sender,
                update_sender,
                _tasks: tasks,
                queue,
                notifier,
                locally_enabled,
            }),
        }
    }

    /// Queues a raw event for sending it to this room.
    ///
    /// This immediately returns, and will push the event to be sent into a
    /// queue, handled in the background.
    ///
    /// Callers are expected to consume [`RoomSendQueueUpdate`] via calling the
    /// [`Self::subscribe()`] method to get updates about the sending of that
    /// event.
    ///
    /// By default, if sending failed on the first attempt, it will be retried a
    /// few times. If sending failed after those retries, the entire client's
    /// sending queue will be disabled, and it will need to be manually
    /// re-enabled by the caller (e.g. after network is back, or when something
    /// has been done about the faulty requests).
    pub fn send_raw(
        &self,
        content: Raw<AnyMessageLikeEventContent>,
        event_type: String,
    ) -> SendRawEvent<'_> {
        SendRawEvent {
            queue: self,
            content: SerializableEventContent::from_raw(content, event_type),
            #[cfg(feature = "unstable-msc4354")]
            sticky_duration: None,
        }
    }

    /// Queues an already serialized event for sending it to this room.
    async fn send_serialized(
        &self,
        content: SerializableEventContent,
        extra_content: Option<serde_json::Map<String, serde_json::Value>>,
        #[cfg(feature = "unstable-msc4354")] sticky_duration: Option<StickyDurationMs>,
    ) -> Result<SendHandle, RoomSendQueueError> {
        let Some(room) = self.inner.room.get() else {
            return Err(RoomSendQueueError::RoomDisappeared);
        };
        if room.state() != RoomState::Joined {
            return Err(RoomSendQueueError::RoomNotJoined);
        }

        // Merge before queueing: a request that can't be merged would be stored
        // and then fail on every send.
        let serialized_event = upload::merge_extra_content(content.clone(), extra_content.clone())?;

        let request = QueuedRequestKind::Event {
            content,
            extra_content,
            #[cfg(feature = "unstable-msc4354")]
            sticky_duration,
        };

        let created_at = MilliSecondsSinceUnixEpoch::now();
        let transaction_id = self.inner.queue.push(request, created_at).await?;
        trace!(%transaction_id, "manager sends a raw event to the background task");

        self.inner.notifier.notify_one();

        let send_handle = SendHandle {

            queued: None,
            room: self.clone(),
            transaction_id: transaction_id.clone(),
            media_handles: vec![],
            created_at,
        };

        self.send_update(RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
            transaction_id,
            content: LocalEchoContent::Event {
                serialized_event,
                send_handle: send_handle.clone(),
                send_error: None,
            },
        }));

        Ok(send_handle)
    }

    /// Queues an event for sending it to this room.
    ///
    /// This immediately returns, and will push the event to be sent into a
    /// queue, handled in the background.
    ///
    /// Callers are expected to consume [`RoomSendQueueUpdate`] via calling the
    /// [`Self::subscribe()`] method to get updates about the sending of that
    /// event.
    ///
    /// By default, if sending failed on the first attempt, it will be retried a
    /// few times. If sending failed after those retries, the entire client's
    /// sending queue will be disabled, and it will need to be manually
    /// re-enabled by the caller (e.g. after network is back, or when something
    /// has been done about the faulty requests).
    pub fn send(&self, content: AnyMessageLikeEventContent) -> SendEvent<'_> {
        SendEvent {
            queue: self,
            content,
            extra_content: None,
            #[cfg(feature = "unstable-msc4354")]
            sticky_duration: None,
        }
    }

    /// Queues a redaction of another event for sending it to this room.
    ///
    /// This immediately returns, and will push the redaction to be sent into a
    /// queue, handled in the background.
    ///
    /// Callers are expected to consume [`RoomSendQueueUpdate`] via calling the
    /// [`Self::subscribe()`] method to get updates about the sending of that
    /// redaction.
    ///
    /// By default, if sending failed on the first attempt, it will be retried a
    /// few times. If sending failed after those retries, the entire client's
    /// sending queue will be disabled, and it will need to be manually
    /// re-enabled by the caller (e.g. after network is back, or when something
    /// has been done about the faulty requests).
    pub async fn redact(
        &self,
        redacts: OwnedEventId,
        reason: Option<&str>,
    ) -> Result<SendHandle, RoomSendQueueError> {
        let Some(room) = self.inner.room.get() else {
            return Err(RoomSendQueueError::RoomDisappeared);
        };
        if room.state() != RoomState::Joined {
            return Err(RoomSendQueueError::RoomNotJoined);
        }

        let request = QueuedRequestKind::Redaction {
            redacts: redacts.clone(),
            reason: reason.map(str::to_owned),
        };

        let created_at = MilliSecondsSinceUnixEpoch::now();
        let transaction_id = self.inner.queue.push(request, created_at).await?;
        trace!(%transaction_id, "manager sends a redaction event to the background task");

        self.inner.notifier.notify_one();

        let send_handle = SendHandle {

            queued: None,
            room: self.clone(),
            transaction_id: transaction_id.clone(),
            media_handles: vec![],
            created_at,
        };

        self.send_update(RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
            transaction_id,
            content: LocalEchoContent::Redaction {
                redacts,
                reason: reason.map(str::to_owned),
                send_handle: send_handle.clone(),
                send_error: None,
            },
        }));

        Ok(send_handle)
    }

    /// Returns the current local requests as well as a receiver to listen to
    /// the send queue updates, as defined in [`RoomSendQueueUpdate`].
    ///
    /// Use [`SendQueue::subscribe`] to subscribe to update for _all rooms_ with
    /// a single receiver.
    pub async fn subscribe(
        &self,
    ) -> Result<(Vec<LocalEcho>, broadcast::Receiver<RoomSendQueueUpdate>), RoomSendQueueError>
    {
        // An update that comes while the echoes are read would be in neither of the
        // two, and a message would seem to be on its way for ever. So listen first, and
        // read once more if something came meanwhile.
        for _ in 0..5 {
            let updates = self.inner.update_sender.subscribe();
            let local_echoes = self.inner.queue.local_echoes(self).await?;
            if updates.is_empty() {
                return Ok((local_echoes, updates));
            }
        }

        // It's very busy. What comes during this look is rather lost than told twice.
        let local_echoes = self.inner.queue.local_echoes(self).await?;
        Ok((local_echoes, self.inner.update_sender.subscribe()))
    }

    /// A task that must be spawned in the async runtime, running in the
    /// background for each room that has a send queue.
    ///
    /// It only progresses forward: nothing can be cancelled at any point, which
    /// makes the implementation not overly complicated to follow.
    #[allow(clippy::too_many_arguments)]
    #[instrument(skip_all, fields(room_id = %room.room_id()))]
    async fn sending_task(
        lane: Lane,
        room: WeakRoom,
        queue: QueueStorage,
        bells: Arc<Bells>,
        global_update_sender: broadcast::Sender<SendQueueUpdate>,
        update_sender: broadcast::Sender<RoomSendQueueUpdate>,
        locally_enabled: Arc<AtomicBool>,
        global_error_sender: broadcast::Sender<SendQueueRoomError>,
        is_dropping: Arc<AtomicBool>,
        report_media_upload_progress: Arc<AtomicBool>,
    ) {
        trace!("spawned the sending task");
        let notifier = bells.of(lane);
        let mut sent_one = false;

        let room_id = room.room_id();

        loop {
            // A request to shut down should be preferred above everything else.
            if is_dropping.load(Ordering::SeqCst) {
                trace!("shutting down!");
                break;
            }

            // Try to apply dependent requests now; those applying to previously
            // failed attempts (local echoes) would succeed now.
            let mut new_updates = Vec::new();
            // What is there once a file is through can be the next part of the same one, and that goes
            // before any other file.
            let is_through = std::mem::take(&mut sent_one);
            if (lane == Lane::Rest || is_through)
                && let Err(err) = queue.apply_dependent_requests(&mut new_updates).await
            {
                warn!("errors when applying dependent requests: {err}");
            }
            match lane {
                // One file can wait for another, or for what was just sent.
                Lane::Rest => bells.files.notify_one(),
                // It's over with one, and its message can go out.
                Lane::Files if is_through => bells.rest.notify_one(),
                Lane::Files => (),
            }

            for up in new_updates {
                send_update(&global_update_sender, &update_sender, room_id, up);
            }

            if !locally_enabled.load(Ordering::SeqCst) {
                trace!("not enabled, sleeping");
                // Wait for an explicit wakeup.
                queue.something_to_do(lane, notifier).await;
                continue;
            }

            let next = queue.peek_next_to_send(lane).await;
            let (queued_request, cancel_upload_rx) = match next {
                Ok(Next::Send(request, cancel_upload_rx)) => (request, cancel_upload_rx),

                Ok(Next::WaitFor(time)) => {
                    let _ = timeout(notifier.notified(), time).await;
                    continue;
                }

                Ok(Next::Nothing) => {
                    trace!("queue is empty, sleeping");
                    // Wait for an explicit wakeup.
                    queue.something_to_do(lane, notifier).await;
                    continue;
                }

                Err(err) => {
                    warn!("error when loading next request to send: {err}");
                    // Don't hammer a failing store; back off a bit before
                    // retrying.
                    matrix_sdk_common::sleep::sleep(STORE_ERROR_BACKOFF).await;
                    continue;
                }
            };

            let txn_id = queued_request.transaction_id.clone();
            sent_one = true;
            trace!(txn_id = %txn_id, "received a request to send!");

            let Some(room) = room.get() else {
                if is_dropping.load(Ordering::SeqCst) {
                    break;
                }
                error!("the weak room couldn't be upgraded but we're not shutting down?");
                continue;
            };

            if let QueuedRequestKind::TakeBack { content, reason } = &queued_request.kind {
                let result = Self::take_back(&room, &txn_id, content, reason.as_deref()).await;

                // The send guard lets nothing go to this room now, not even the
                // empty event. People stopped this one, so it waits for that.
                if matches!(&result, Err(err @ crate::Error::SendQueueWedgeError(_)) if !is_recoverable(err))
                {
                    let reason = QueueWedgeError::GenericApiError { msg: NOT_TAKEN_BACK.to_owned() };
                    if let Err(err) = queue.mark_as_wedged(&txn_id, reason).await {
                        error!("couldn't keep a cancelled event, disabling the queue: {err}");
                        locally_enabled.store(false, Ordering::SeqCst);
                    }
                    continue;
                }

                queue.mark_as_not_being_sent(&txn_id, Duration::ZERO).await;

                match result {
                    Err(err) if is_recoverable(&err) => {
                        locally_enabled.store(false, Ordering::SeqCst);
                        warn!(txn_id = %txn_id, "Couldn't ask for a cancelled event yet: {err}");
                        let _ = global_error_sender.send(SendQueueRoomError {
                            room_id: room_id.to_owned(),
                            error: Arc::new(err),
                            is_recoverable: true,
                        });
                        continue;
                    }
                    Err(err) => warn!(txn_id = %txn_id, "Couldn't take an event back: {err}"),
                    Ok(()) => {}
                }

                if let Err(err) = queue.remove(&txn_id).await {
                    error!("couldn't forget a cancelled event, disabling the queue: {err}");
                    locally_enabled.store(false, Ordering::SeqCst);
                }
                continue;
            }

            // If this is a media/gallery upload, prepare the following:
            //
            // - transaction id for the related media event request,
            // - progress metadata to feed the final media upload progress
            // - an observable to watch the media upload progress.
            let (related_txn_id, media_upload_progress_info, http_progress) =
                if let QueuedRequestKind::MediaUpload {
                    cache_key,
                    thumbnail_source,
                    #[cfg(feature = "unstable-msc4274")]
                    accumulated,
                    related_to,
                    ..
                } = &queued_request.kind
                {
                    // Prepare to watch and communicate the request's progress
                    // for media uploads, if it has been requested.
                    let (media_upload_progress_info, http_progress) =
                        if report_media_upload_progress.load(Ordering::SeqCst) {
                            let media_upload_progress_info =
                                RoomSendQueue::create_media_upload_progress_info(
                                    &queued_request.transaction_id,
                                    related_to,
                                    cache_key,
                                    thumbnail_source.as_ref(),
                                    #[cfg(feature = "unstable-msc4274")]
                                    accumulated,
                                    &room,
                                    &queue,
                                )
                                .await;

                            let progress = RoomSendQueue::create_media_upload_progress_observable(
                                &media_upload_progress_info,
                                related_to,
                                &update_sender,
                            );

                            (Some(media_upload_progress_info), Some(progress))
                        } else {
                            Default::default()
                        };

                    (Some(related_to.clone()), media_upload_progress_info, http_progress)
                } else {
                    Default::default()
                };

            // What was written after a file wants to know how long that takes.
            if lane == Lane::Files {
                bells.rest.notify_one();
            }
            if let Some(related_to) = &related_txn_id {
                let _ = room.client().send_queue().data().files_sender.send(related_to.clone());
            }
            let result =
                Self::handle_request(&room, queued_request, cancel_upload_rx, http_progress).await;
            match result {
                Ok((Some(parent_key), encryption_info, _place)) => match queue
                    .mark_as_sent_however_long(&txn_id, &parent_key, &is_dropping)
                    .await
                {
                    Ok(()) => match parent_key {
                        SentRequestKey::Event { event_id, event, event_type } => {
                            send_update(
                                &global_update_sender,
                                &update_sender,
                                room_id,
                                RoomSendQueueUpdate::SentEvent {
                                    transaction_id: txn_id.clone(),
                                    event_id: event_id.clone(),
                                },
                            );

                            // The event has been sent to the server and the
                            // server has received it. Yepee! Now, we usually
                            // wait on the server to give us back the event via
                            // the sync.
                            //
                            // Problem: sometimes the network lags, can be down,
                            // or the server may be slow; well, anything can
                            // happen.
                            //
                            // It results in a weird situation where the user
                            // sees its event being sent, then disappears before
                            // it's received again from the server.
                            //
                            // To avoid this situation, we eagerly save the
                            // event in the Event Cache. It's similar to what
                            // would happen if the event was echoed back from
                            // the server via the sync, but we avoid any network
                            // issues. The Event Cache is smart enough to
                            // deduplicate events based on the event ID, so it's
                            // safe to do that.
                            //
                            // If this little feature fails, it MUST NOT stop
                            // the Send Queue. Any errors are logged, but the
                            // Send Queue will continue as if everything
                            // happened successfully. This feature is not
                            // considered “crucial”.
                            if let Some(event_cache) = room.client().event_cache()
                                && let Ok((room_event_cache, _drop_handles)) =
                                    event_cache.room(room.room_id()).await
                            {
                                #[cfg_attr(not(feature = "post-quantum"), allow(unused_mut))]
                                let mut event = build_timeline_event(
                                    &event_id,
                                    sent_at().get(),
                                    room.client().user_id().expect("Client must be logged-in"),
                                    &event_type,
                                    event.into_json(),
                                );
                                // As the server says it to this device. Without it, the timeline
                                // can't tell which local echo this is before it hears of the
                                // answer, and shows the message twice, or with the words from
                                // before it was rewritten.
                                #[cfg(feature = "post-quantum")]
                                {
                                    event["unsigned"]["transaction_id"] = txn_id.as_str().into();
                                }
                                // As it stands in what the others get.
                                #[cfg(feature = "post-quantum")]
                                if encryption_info.is_some()
                                    && let Some(machine) =
                                        room.client().olm_machine().await.as_ref()
                                    && machine.signs_deletions().await
                                {
                                    use matrix_sdk_base::crypto::{
                                        NAMED_DELETIONS, SIGNED_DELETIONS,
                                    };
                                    event[SIGNED_DELETIONS] = true.into();
                                    event[NAMED_DELETIONS] = true.into();
                                }
                                // If the answer to an earlier try got lost, the server has the
                                // words from that one, in another place. So all are kept.
                                #[cfg(feature = "post-quantum")]
                                if let Some(places) = _place {
                                    use matrix_sdk_base::crypto::olm::{PLACE, PLACES, WRITTEN};
                                    match &places[..] {
                                        [] => (),
                                        [place] => event[PLACE] = place.as_str().into(),
                                        _ => event[PLACES] = places.into(),
                                    }
                                    // Without a time an edit would count as older than the one of
                                    // another device.
                                    if let Some(now) = crate::server_clock::there_for_sure() {
                                        event[WRITTEN] = u64::from(now.get()).into();
                                    }
                                }

                                let timeline_event = match serde_json::value::to_raw_value(&event)
                                    .map(Raw::from_json)
                                {
                                    Ok(event) => match encryption_info {
                                        #[cfg(feature = "e2e-encryption")]
                                        Some(encryption_info) => {
                                            use matrix_sdk_base::deserialized_responses::DecryptedRoomEvent;
                                            let decrypted_event = DecryptedRoomEvent {
                                                event: event.cast_unchecked(),
                                                encryption_info: Arc::new(encryption_info),
                                                unsigned_encryption_info: None,
                                            };
                                            Some(TimelineEvent::from_decrypted(
                                                decrypted_event,
                                                None,
                                            ))
                                        }
                                        _ => Some(TimelineEvent::from_plaintext(event)),
                                    },
                                    Err(err) => {
                                        error!(
                                            ?err,
                                            "Failed to build the (sync) event before the saving in the Event Cache"
                                        );
                                        None
                                    }
                                };

                                // In case of an error, just log the error but
                                // don't stop the Send Queue. This feature is
                                // not crucial.
                                if let Some(timeline_event) = timeline_event
                                    && let Err(err) = room_event_cache
                                        .insert_sent_event_from_send_queue(timeline_event)
                                        .await
                                {
                                    error!(
                                        ?err,
                                        "Failed to save the sent event in the Event Cache"
                                    );
                                }
                            } else {
                                info!(
                                    "Cannot insert the sent event in the Event Cache because \
                                    either the room no longer exists, or the Room Event Cache cannot be retrieved"
                                );
                            }
                        }

                        SentRequestKey::Media(sent_media_info) => {
                            // Generate some final progress information, even if
                            // incremental progress wasn't requested.
                            let index =
                                media_upload_progress_info.as_ref().map_or(0, |info| info.index);
                            let progress = media_upload_progress_info
                                .as_ref()
                                .map(|info| {
                                    AbstractProgress { current: info.bytes, total: info.bytes }
                                        + info.offsets
                                })
                                .unwrap_or(AbstractProgress { current: 1, total: 1 });

                            // Purposefully don't use `send_update` here,
                            // because we don't want to notify the global
                            // listeners about an upload progress update.
                            let _ = update_sender.send(RoomSendQueueUpdate::MediaUpload {
                                related_to: related_txn_id.as_ref().unwrap_or(&txn_id).clone(),
                                file: Some(sent_media_info.file),
                                index,
                                progress,
                            });
                        }

                        SentRequestKey::Redaction { event_id, redacts, reason } => {
                            send_update(
                                &global_update_sender,
                                &update_sender,
                                room_id,
                                RoomSendQueueUpdate::SentEvent {
                                    transaction_id: txn_id,
                                    event_id: event_id.clone(),
                                },
                            );

                            // The redaction event has been sent to the server
                            // and the server has received it. It's safe to
                            // cache the event now to avoid any inconsistencies
                            // until the server sends down the remote echo via
                            // the sync.
                            if let Some(event_cache) = room.client().event_cache()
                                && let Ok((room_event_cache, _drop_handles)) =
                                    event_cache.room(room.room_id()).await
                            {
                                let content_field_redacts = room.version().is_some_and(|id| {
                                    id.rules()
                                        .is_some_and(|rules| rules.redaction.content_field_redacts)
                                });

                                let event = build_redaction_event(
                                    &event_id,
                                    sent_at().get(),
                                    room.client().user_id().expect("Client must be logged-in"),
                                    &redacts,
                                    reason.as_deref(),
                                    content_field_redacts,
                                );

                                let timeline_event = match serde_json::value::to_raw_value(&event)
                                    .map(Raw::from_json)
                                {
                                    Ok(event) => Some(TimelineEvent::from_plaintext(event)),
                                    Err(err) => {
                                        error!(
                                            ?err,
                                            "Failed to build the (sync) redaction event before the saving in the Event Cache"
                                        );
                                        None
                                    }
                                };

                                // In case of an error, just log the error but
                                // don't stop the Send Queue. This feature is
                                // not crucial.
                                if let Some(timeline_event) = timeline_event
                                    && let Err(err) = room_event_cache
                                        .insert_sent_event_from_send_queue(timeline_event)
                                        .await
                                {
                                    error!(
                                        ?err,
                                        "Failed to save the sent redaction event in the Event Cache"
                                    );
                                }
                            } else {
                                info!(
                                    "Cannot insert the sent redaction event in the Event Cache because \
                                    either the room no longer exists, or the Room Event Cache cannot be retrieved"
                                );
                            }
                        }
                    },

                    Err(err) => {
                        warn!("unable to mark queued request as sent: {err}");
                    }
                },

                Ok((None, ..)) => {
                    debug!("Request has been aborted while running, continuing.");
                }

                // The server already has this exact reaction from us (sent from
                // another device, or by an earlier attempt it no longer
                // remembers), so there's nothing left to do. Wedging would
                // block the room for good: every retry gets the same answer.
                Err(err)
                    if err.client_api_error_kind() == Some(&ErrorKind::DuplicateAnnotation) =>
                {
                    debug!(txn_id = %txn_id, "the server already has this reaction, dropping it");

                    queue.mark_as_not_being_sent(&txn_id, Duration::ZERO).await;

                    match queue.remove(&txn_id).await {
                        Ok(true) => send_update(
                            &global_update_sender,
                            &update_sender,
                            room_id,
                            RoomSendQueueUpdate::CancelledLocalEvent { transaction_id: txn_id },
                        ),

                        // Removed meanwhile (aborted before we got here);
                        // nothing to report.
                        Ok(false) => {}

                        Err(storage_error) => {
                            // Still queued, so it would be sent again right
                            // away, over and over: stop the queue instead.
                            error!(
                                txn_id = %txn_id,
                                "couldn't drop the duplicate reaction, disabling the queue: {storage_error}"
                            );
                            locally_enabled.store(false, Ordering::SeqCst);
                        }
                    }
                }

                Err(err) => {
                    let is_recoverable = is_recoverable(&err);
                    

                    if is_recoverable {
                        // Disable the queue for this room; there's nothing else
                        // blocking it, and whatever caused the failure is
                        // likely to affect the next requests too.
                        locally_enabled.store(false, Ordering::SeqCst);

                        warn!(txn_id = %txn_id, error = ?err, "Recoverable error when sending request: {err}, disabling send queue");

                        // In this case, we intentionally keep the request in
                        // the queue, but mark it as not being sent anymore.
                        let said_no = err.as_client_api_error().is_some();
                        let more = if said_no { REFUSED } else { Duration::ZERO };
                        queue.mark_as_not_being_sent(&txn_id, more).await;

                        // Let observers know about a failure _after_ we've
                        // marked the item as not being sent anymore. Otherwise,
                        // there's a possible race where a caller might try to
                        // remove an item, while it's still marked as being
                        // sent, resulting in a cancellation failure.
                    } else {
                        warn!(txn_id = %txn_id, error = ?err, "Unrecoverable error when sending request: {err}");

                        // Mark the request as wedged, so it's not picked at any
                        // future point; it will also block subsequent requests
                        // in the same room from being sent, until it's unwedged
                        // or removed, so as to preserve ordering.
                        if let Err(storage_error) =
                            queue.mark_as_wedged(&txn_id, QueueWedgeError::from(&err)).await
                        {
                            // Nothing recorded the wedge, so the request would
                            // be picked up and sent again right away, over and
                            // over; disabling the queue is the only brake left.
                            error!(
                                "unable to mark request as wedged, disabling the queue: {storage_error}"
                            );
                            locally_enabled.store(false, Ordering::SeqCst);
                        }
                    }

                    let error = Arc::new(err);

                    let _ = global_error_sender.send(SendQueueRoomError {
                        room_id: room_id.to_owned(),
                        error: error.clone(),
                        is_recoverable,
                    });

                    send_update(
                        &global_update_sender,
                        &update_sender,
                        room_id,
                        RoomSendQueueUpdate::SendError {
                            transaction_id: related_txn_id.unwrap_or(txn_id),
                            error,
                            is_recoverable,
                        },
                    );
                }
            }
        }

        info!("exited sending task");
    }

    /// Takes an event back that the server may have, though its answer never
    /// came.
    ///
    /// The server knows an event by its transaction ID. So something empty is
    /// sent with the same one: the answer names the event that's already
    /// there, or else the empty one, which nobody shows.
    async fn take_back(
        room: &Room,
        transaction_id: &TransactionId,
        content: &SerializableEventContent,
        reason: Option<&str>,
    ) -> Result<(), crate::Error> {
        if !room.latest_encryption_state().await?.is_encrypted() {
            return Ok(());
        }

        let config = RequestConfig::new().disable_retry();
        let nothing = Raw::new(&serde_json::json!({}))?.cast_unchecked();
        let event_id = room
            .send_raw("app.nacre.nothing", &nothing)
            .with_transaction_id(transaction_id)
            .with_request_config(config)
            .await?
            .response
            .event_id;

        let (content, _) = content.raw();
        redact_own_event(room, &event_id, content, reason, None).await
    }

    /// Handles a single request and returns the [`SentRequestKey`] on success
    /// (unless the request was cancelled, in which case it'll return `None`).
    async fn handle_request(
        room: &Room,
        request: QueuedRequest,
        cancel_upload_rx: Option<oneshot::Receiver<()>>,
        progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> Result<(Option<SentRequestKey>, Option<EncryptionInfo>, Option<Vec<String>>), crate::Error>
    {
        match request.kind {
            QueuedRequestKind::Event {
                content,
                extra_content,
                #[cfg(feature = "unstable-msc4354")]
                sticky_duration,
            } => {
                let (mut event, event_type) = upload::merge_extra_content(content, extra_content)
                    .map_err(|err| crate::Error::UnknownError(Box::new(err)))?
                    .into_raw();

                if waited(request.created_at, MilliSecondsSinceUnixEpoch::now()) {
                    event = went_out_late(event)?;
                }

                // In the post-quantum mode, each try begins from the start: someone can have
                // joined since the last one, and couldn't open what was encrypted then.
                let config = if cfg!(feature = "post-quantum") {
                    RequestConfig::new().disable_retry()
                } else {
                    RequestConfig::short_retry()
                };
                let future = room
                    .send_raw(&event_type, &event)
                    .with_transaction_id(&request.transaction_id)
                    .with_request_config(config)
                    .noted();

                #[cfg(feature = "unstable-msc4354")]
                let future = match sticky_duration {
                    Some(duration) => {
                        future.with_sticky_duration(Duration::from_millis(duration.get().into()))
                    }
                    None => future,
                };

                let result = match future.await {
                    Ok(result) => result,
                    Err(error) => match is_there_as(&error) {
                        Some(event_id) => {
                            let sent = SentRequestKey::Event { event_id, event, event_type };
                            return Ok((Some(sent), None, None));
                        }
                        None => return Err(error),
                    },
                };

                trace!(txn_id = %request.transaction_id, event_id = %result.response.event_id, "event successfully sent");

                // As the others get it, with what the app put in at the last moment.
                #[cfg(feature = "post-quantum")]
                let place = result.as_sent.map(|(content, places)| {
                    event = content;
                    places
                });
                #[cfg(not(feature = "post-quantum"))]
                let place = None;

                Ok((
                    Some(SentRequestKey::Event {
                        event_id: result.response.event_id,
                        event,
                        event_type,
                    }),
                    result.encryption_info,
                    place,
                ))
            }

            QueuedRequestKind::MediaUpload {
                content_type,
                cache_key,
                thumbnail_source,
                related_to: relates_to,
                #[cfg(feature = "unstable-msc4274")]
                accumulated,
            } => {
                trace!(%relates_to, "uploading media related to event");

                let fut = async move {
                    let data = room
                        .client()
                        .media_store()
                        .lock()
                        .await?
                        .get_media_content(&cache_key)
                        .await?
                        .ok_or(crate::Error::SendQueueWedgeError(Box::new(
                            QueueWedgeError::MissingMediaContent,
                        )))?;

                    let mime = Mime::from_str(&content_type).map_err(|_| {
                        crate::Error::SendQueueWedgeError(Box::new(
                            QueueWedgeError::InvalidMimeType { mime_type: content_type.clone() },
                        ))
                    })?;

                    let progress = progress.unwrap_or_default();

                    // Not part of the upstream SDK: the server looks at the access token
                    // when the last byte is there. With one that is over by then, all of it
                    // would go a second time.
                    if data.len() > TAKES_A_WHILE
                        && let Err(err) = room.client().refresh_access_token().await
                    {
                        debug!("no new access token before an upload: {err}");
                    }

                    #[cfg(feature = "e2e-encryption")]
                    let media_source = if room.latest_encryption_state().await?.is_encrypted() {
                        trace!("upload will be encrypted (encrypted room)");

                        let mut cursor = std::io::Cursor::new(data);
                        let req = room
                            .client
                            .upload_encrypted_file(&mut cursor)
                            .with_request_config(RequestConfig::short_retry())
                            .with_send_progress_observable(progress.clone());
                        let encrypted_file = while_it_moves(progress, req).await?;

                        MediaSource::Encrypted(Box::new(encrypted_file))
                    } else {
                        trace!("upload will be in clear text (room without encryption)");
                        #[cfg(feature = "post-quantum")]
                        room.may_send_in_the_clear().await?;

                        let request_config = RequestConfig::short_retry()
                            .timeout(Media::reasonable_upload_timeout(&data));
                        let req = room
                            .client()
                            .media()
                            .upload(&mime, data, Some(request_config))
                            .with_send_progress_observable(progress.clone());
                        let res = while_it_moves(progress, async { Ok(req.await?) }).await?;

                        MediaSource::Plain(res.content_uri)
                    };

                    #[cfg(not(feature = "e2e-encryption"))]
                    let media_source = {
                        let request_config = RequestConfig::short_retry()
                            .timeout(Media::reasonable_upload_timeout(&data));
                        let req = room
                            .client()
                            .media()
                            .upload(&mime, data, Some(request_config))
                            .with_send_progress_observable(progress.clone());
                        let res = while_it_moves(progress, async { Ok(req.await?) }).await?;
                        MediaSource::Plain(res.content_uri)
                    };

                    let uri = match &media_source {
                        MediaSource::Plain(uri) => uri,
                        MediaSource::Encrypted(encrypted_file) => &encrypted_file.url,
                    };
                    trace!(%relates_to, mxc_uri = %uri, "media successfully uploaded");

                    Ok((
                        Some(SentRequestKey::Media(SentMediaInfo {
                            file: media_source,
                            thumbnail: thumbnail_source,
                            #[cfg(feature = "unstable-msc4274")]
                            accumulated,
                        })),
                        None,
                        None,
                    ))
                };

                let wait_for_cancel = async move {
                    if let Some(rx) = cancel_upload_rx {
                        rx.await
                    } else {
                        std::future::pending().await
                    }
                };

                tokio::select! {
                    biased;

                    _ = wait_for_cancel => {
                        Ok((None, None, None))
                    }

                    res = fut => {
                        res
                    }
                }
            }

            QueuedRequestKind::Redaction { redacts, reason } => {
                let result = room
                    .redact(&redacts, reason.as_deref(), Some(request.transaction_id.clone()))
                    .await?;

                trace!(txn_id = %request.transaction_id, event_id = %result.event_id, "redaction successfully sent");

                Ok((
                    Some(SentRequestKey::Redaction { event_id: result.event_id, redacts, reason }),
                    None,
                    None,
                ))
            }

            // The sending task does it.
            QueuedRequestKind::TakeBack { .. } => Ok((None, None, None)),
        }
    }

    /// Returns whether the room is enabled, at the room level.
    pub fn is_enabled(&self) -> bool {
        self.inner.locally_enabled.load(Ordering::SeqCst)
    }

    /// Set the locally enabled flag for this room queue.
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.locally_enabled.store(enabled, Ordering::SeqCst);

        // No need to wake a task to tell it it's been disabled, so only notify
        // if we're re-enabling the queue.
        if enabled {
            self.inner.notifier.notify_one();
        }
    }

    /// Send an update on the room send queue channel, and on the global send
    /// queue channel, i.e. it sends a [`RoomSendQueueUpdate`] and a
    /// [`SendQueueUpdate`].
    fn send_update(&self, update: RoomSendQueueUpdate) {
        let _ = self.inner.update_sender.send(update.clone());
        let _ = self
            .inner
            .global_update_sender
            .send(SendQueueUpdate { room_id: self.inner.room.room_id().to_owned(), update });
    }

    /// Events that were cancelled when the server may have had them already, and
    /// that the send guard didn't let this device ask for: try once more.
    pub async fn take_back_again(&self) {
        self.unwedge_requests(&is_not_taken_back).await;
    }

    /// Clear the wedged status of every request that was wedged for one kind of
    /// reason.
    async fn unwedge_requests(&self, kind: Kind<'_>) {
        let transaction_ids = match self.inner.queue.wedged_requests(kind).await {
            Ok(transaction_ids) => transaction_ids,
            Err(err) => {
                warn!("error when looking for wedged requests: {err}");
                return;
            }
        };

        for (transaction_id, shown_as) in transaction_ids {
            if let Err(err) = self.unwedge_request(&transaction_id, &shown_as).await {
                warn!(%transaction_id, "error when unwedging a request: {err}");
            }
        }
    }

    /// Clear a request's wedged status and wake the queue up so it's tried
    /// again.
    ///
    /// `shown_as` is the transaction id of the event that people see: for an
    /// upload, it's the one of the event that the media belongs to.
    async fn unwedge_request(
        &self,
        transaction_id: &TransactionId,
        shown_as: &TransactionId,
    ) -> Result<(), RoomSendQueueError> {
        self.inner
            .queue
            .mark_as_unwedged(transaction_id)
            .await
            .map_err(RoomSendQueueError::StorageError)?;

        // Wake up the queue, in case the room was asleep before unwedging the
        // request.
        self.inner.notifier.notify_one();

        self.send_update(RoomSendQueueUpdate::RetryEvent { transaction_id: shown_as.to_owned() });

        Ok(())
    }
}

fn send_update(
    global_update_sender: &broadcast::Sender<SendQueueUpdate>,
    update_sender: &broadcast::Sender<RoomSendQueueUpdate>,
    room_id: &RoomId,
    update: RoomSendQueueUpdate,
) {
    let _ = update_sender.send(update.clone());
    let _ = global_update_sender.send(SendQueueUpdate { room_id: room_id.to_owned(), update });
}

impl From<&crate::Error> for QueueWedgeError {
    fn from(value: &crate::Error) -> Self {
        match value {
            #[cfg(feature = "e2e-encryption")]
            crate::Error::OlmError(error) => match &**error {
                OlmError::SessionRecipientCollectionError(error) => match error {
                    SessionRecipientCollectionError::VerifiedUserHasUnsignedDevice(user_map) => {
                        QueueWedgeError::InsecureDevices { user_device_map: user_map.clone() }
                    }

                    SessionRecipientCollectionError::VerifiedUserChangedIdentity(users) => {
                        QueueWedgeError::IdentityViolations { users: users.clone() }
                    }

                    SessionRecipientCollectionError::CrossSigningNotSetup
                    | SessionRecipientCollectionError::SendingFromUnverifiedDevice => {
                        QueueWedgeError::CrossVerificationRequired
                    }
                },
                _ => QueueWedgeError::GenericApiError { msg: value.to_string() },
            },

            // Flatten errors of `Self` type.
            crate::Error::SendQueueWedgeError(error) => *error.clone(),

            crate::Error::Http(error) if error.is_rejected_token() => {
                QueueWedgeError::ExpiredAccessToken
            }

            // Not part of the upstream SDK: the server takes that from an
            // approved device only, see nacre_events.py.
            crate::Error::Http(error)
                if error
                    .client_api_error_kind()
                    .is_some_and(|kind| kind.errcode().as_str() == "M_NACRE_NOT_APPROVED") =>
            {
                QueueWedgeError::CrossVerificationRequired
            }

            _ => QueueWedgeError::GenericApiError { msg: value.to_string() },
        }
    }
}

struct RoomSendQueueInner {
    /// The room which this send queue relates to.
    room: WeakRoom,

    /// Global sender to send [`SendQueueUpdate`].
    ///
    /// See [`SendQueue::subscribe`].
    global_update_sender: broadcast::Sender<SendQueueUpdate>,

    /// Broadcaster for notifications about the statuses of requests to be sent.
    ///
    /// Can be subscribed to from the outside.
    ///
    /// See [`RoomSendQueue::subscribe`].
    update_sender: broadcast::Sender<RoomSendQueueUpdate>,

    /// Queue of requests that are either to be sent, or being sent.
    ///
    /// When a request has been sent to the server, it is removed from that
    /// queue _after_ being sent. That way, we will retry sending upon failure,
    /// in the same order requests have been inserted in the first place.
    queue: QueueStorage,

    /// A notifier that's updated any time common data is touched (stopped or
    /// enabled statuses), or the associated room [`QueueStorage`].
    notifier: Arc<Bells>,

    /// Should the room process new requests or not (because e.g. it might be
    /// running off the network)?
    locally_enabled: Arc<AtomicBool>,

    /// Handles to the actual sending tasks, one for each [`Lane`]. Unused, but
    /// kept alive along this data structure.
    _tasks: [BackgroundTaskHandle; 2],
}

/// Not part of the upstream SDK, where one task sends everything of a room, one
/// after the other: a large film holds up what was written after it for many
/// minutes then. So files have a task of their own, and one that takes long is
/// passed by what was written after it.
#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Files,
    Rest,
}

/// Wakes up the tasks of a room.
#[derive(Default)]
struct Bells {
    files: Notify,
    rest: Notify,
}

impl Bells {
    fn notify_one(&self) {
        self.files.notify_one();
        self.rest.notify_one();
    }

    fn of(&self, lane: Lane) -> &Notify {
        match lane {
            Lane::Files => &self.files,
            Lane::Rest => &self.rest,
        }
    }
}

/// For this long a file goes first, as it was sent first. Most are through by
/// then, and “that was yesterday” belongs behind its photo.
const FILE_GOES_FIRST: Duration = Duration::from_secs(8);

/// A server that takes messages and no files says so at once, each time.
const REFUSED: Duration = Duration::from_secs(3);

/// What a task of a room does next.
enum Next {
    Send(QueuedRequest, Option<oneshot::Receiver<()>>),
    /// A file is on its way, and goes first for so much longer.
    WaitFor(Duration),
    Nothing,
}

/// Information about a request being sent right this moment.
struct BeingSentInfo {
    /// Transaction id of the thing being sent.
    transaction_id: OwnedTransactionId,

    /// Since when.
    since: Instant,

    /// For an upload request, a trigger to cancel the upload before it
    /// completes.
    cancel_upload: Option<oneshot::Sender<()>>,
}

impl BeingSentInfo {
    /// Aborts the upload, if a trigger is available.
    ///
    /// Consumes the object because the sender is a oneshot and will be consumed
    /// upon sending.
    fn cancel_upload(self) -> bool {
        if let Some(cancel_upload) = self.cancel_upload {
            let _ = cancel_upload.send(());
            true
        } else {
            false
        }
    }
}

/// What is being sent at the moment: no more than one of each [`Lane`].
#[derive(Default)]
struct BeingSent(
    Vec<BeingSentInfo>,
    /// For how long each file was on its way before, without the time in which nothing could be sent. On a
    /// line that breaks again and again it begins anew every few seconds.
    HashMap<OwnedTransactionId, Duration>,
);

impl BeingSent {
    fn get(&self, transaction_id: &TransactionId) -> Option<&BeingSentInfo> {
        self.0.iter().find(|info| info.transaction_id == transaction_id)
    }

    fn has(&self, transaction_id: &TransactionId) -> bool {
        self.get(transaction_id).is_some()
    }

    /// For how long a file has been on its way, with all its tries.
    fn took(&self, transaction_id: &TransactionId) -> Duration {
        let now = self.get(transaction_id).map(|info| info.since.elapsed());
        self.1.get(transaction_id).copied().unwrap_or_default() + now.unwrap_or_default()
    }

    fn take(&mut self, transaction_id: &TransactionId) -> Option<BeingSentInfo> {
        let at = self.0.iter().position(|info| info.transaction_id == transaction_id)?;
        Some(self.0.remove(at))
    }
}

/// A specialized lock that guards both against the state store and the
/// [`Self::being_sent`] data.
#[derive(Clone)]
struct StoreLock {
    /// Reference to the client, to get access to the underlying store.
    client: WeakClient,

    /// The queued requests that are being sent at the moment, along with
    /// associated data that can be useful to act upon them.
    ///
    /// Also used as the lock to access the state store.
    being_sent: Arc<Mutex<BeingSent>>,
}

impl StoreLock {
    /// Gets a hold of the locked store and [`Self::being_sent`] pair.
    async fn lock(&self) -> StoreLockGuard {
        StoreLockGuard {
            client: self.client.clone(),
            being_sent: self.being_sent.clone().lock_owned().await,
        }
    }
}

/// A lock guard obtained through locking with [`StoreLock`]. `being_sent` data.
struct StoreLockGuard {
    /// Reference to the client, to get access to the underlying store.
    client: WeakClient,

    /// The queued requests that are being sent at the moment, along with
    /// associated data that can be useful to act upon them.
    being_sent: OwnedMutexGuard<BeingSent>,
}

impl StoreLockGuard {
    /// Get a client from the locked state, useful to get a handle on a store.
    fn client(&self) -> Result<Client, RoomSendQueueStorageError> {
        self.client.get().ok_or(RoomSendQueueStorageError::ClientShuttingDown)
    }
}

#[derive(Clone)]
struct QueueStorage {
    /// A lock to make sure the state store is only accessed once at a time, to
    /// make some store operations atomic.
    store: StoreLock,

    /// To which room is this storage related.
    room_id: OwnedRoomId,

    /// In-memory mapping of media transaction IDs to thumbnail sizes for the
    /// purpose of progress reporting.
    ///
    /// The keys are the transaction IDs for sending the media or gallery event
    /// after all uploads have finished. This allows us to easily clean up the
    /// cache after the event was sent.
    ///
    /// For media uploads, the value vector will always have a single element.
    ///
    /// For galleries, some gallery items might not have a thumbnail while
    /// others do. Since we access the thumbnails by their index within the
    /// gallery, the vector needs to hold optional usize's.
    thumbnail_file_sizes: Arc<SyncMutex<HashMap<OwnedTransactionId, Vec<Option<usize>>>>>,

    /// Not part of the upstream SDK: a change waits for its message, which the
    /// server didn't give back. It isn't asked again before this moment.
    changes_wait: Arc<SyncMutex<Option<Instant>>>,
}

impl QueueStorage {
    /// Default priority for a queued request.
    const LOW_PRIORITY: usize = 0;

    /// High priority for a queued request that must be handled before others.
    const HIGH_PRIORITY: usize = 10;

    /// Create a new queue for queuing requests to be sent later.
    fn new(client: WeakClient, room: OwnedRoomId) -> Self {
        Self {
            room_id: room,
            store: StoreLock { client, being_sent: Default::default() },
            thumbnail_file_sizes: Default::default(),
            changes_wait: Default::default(),
        }
    }

    /// Wait until there's something to do. Not part of the upstream SDK: also
    /// until a waiting change is tried again, because nobody else wakes this up.
    async fn something_to_do(&self, lane: Lane, notifier: &Notify) {
        let wait = self.changes_wait.lock().filter(|_| lane == Lane::Rest);
        match wait {
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                if timeout(notifier.notified(), left).await.is_err() {
                    // The next try says it again, if there's still one to come. Otherwise
                    // this would go round and round without a pause.
                    *self.changes_wait.lock() = None;
                }
            }
            None => notifier.notified().await,
        }
    }

    /// Push a new event to be sent in the queue, with a default priority of 0.
    ///
    /// Returns the transaction id chosen to identify the request.
    async fn push(
        &self,
        request: QueuedRequestKind,
        created_at: MilliSecondsSinceUnixEpoch,
    ) -> Result<OwnedTransactionId, RoomSendQueueStorageError> {
        let transaction_id = TransactionId::new();

        self.store
            .lock()
            .await
            .client()?
            .state_store()
            .save_send_queue_request(
                &self.room_id,
                transaction_id.clone(),
                created_at,
                request,
                Self::LOW_PRIORITY,
            )
            .await?;

        Ok(transaction_id)
    }

    /// Peeks the next request to be sent, marking it as being sent.
    ///
    /// It is required to call [`Self::mark_as_sent`] after it's been
    /// effectively sent.
    async fn peek_next_to_send(&self, lane: Lane) -> Result<Next, RoomSendQueueStorageError> {
        let mut guard = self.store.lock().await;
        let queued_requests =
            guard.client()?.state_store().load_send_queue_requests(&self.room_id).await?;

        // Not part of the upstream SDK: a request that failed for good stays in
        // the chat as "not sent", and the ones after it go on. Upstream it holds
        // them all up, to keep the order. Then one file that's too big stopped
        // everything that was written after it, without a word about why.
        let request: Option<QueuedRequest> = {
            let is_file = |request: &QueuedRequest| {
                matches!(request.kind, QueuedRequestKind::MediaUpload { .. })
            };
            let mut waiting =
                queued_requests.iter().filter(|queued| !queued.is_wedged()).peekable();
            let next = match (lane, waiting.peek().copied()) {
                // What stands before a file goes first.
                (Lane::Files, first) => first.filter(|first| is_file(first)),
                (Lane::Rest, Some(first)) if is_file(first) => {
                    let next = waiting.find(|request| !is_file(request));
                    if next.is_none() {
                        return Ok(Next::Nothing);
                    }
                    // Not always the first one: an older file can be tried again meanwhile.
                    let files = || queued_requests.iter().filter(|request| is_file(request));
                    let took = files().map(|file| guard.being_sent.took(&file.transaction_id)).max();
                    let left = FILE_GOES_FIRST.saturating_sub(took.unwrap_or_default());
                    if left.is_zero() {
                        next
                    } else if files().any(|file| guard.being_sent.has(&file.transaction_id)) {
                        return Ok(Next::WaitFor(left));
                    } else {
                        // It's about to go. Whoever sends it says so.
                        return Ok(Next::Nothing);
                    }
                }
                (Lane::Rest, first) => first,
            };
            next.cloned()
        };
        if let Some(request) = request {
            let (cancel_upload_tx, cancel_upload_rx) =
                if matches!(request.kind, QueuedRequestKind::MediaUpload { .. }) {
                    let (tx, rx) = oneshot::channel();
                    (Some(tx), Some(rx))
                } else {
                    Default::default()
                };

            if guard.being_sent.take(&request.transaction_id).is_some() {
                error!(
                    txn_id = ?request.transaction_id,
                    "a previous request was still active while picking a new one"
                );
            }
            let is_there = |id: &OwnedTransactionId| {
                queued_requests.iter().any(|request| request.transaction_id == *id)
            };
            guard.being_sent.1.retain(|id, _| is_there(id));
            guard.being_sent.0.push(BeingSentInfo {
                transaction_id: request.transaction_id.clone(),
                since: Instant::now(),
                cancel_upload: cancel_upload_tx,
            });

            Ok(Next::Send(request, cancel_upload_rx))
        } else {
            Ok(Next::Nothing)
        }
    }

    /// Marks a request popped with [`Self::peek_next_to_send`] and identified
    /// with the given transaction id as not being sent anymore, so it can be
    /// removed from the queue later.
    async fn mark_as_not_being_sent(&self, transaction_id: &TransactionId, more: Duration) {
        let mut guard = self.store.lock().await;
        if let Some(info) = guard.being_sent.take(transaction_id) {
            let took = guard.being_sent.1.entry(info.transaction_id).or_default();
            *took = took.saturating_add(info.since.elapsed() + more);
        } else {
            error!(txn_id = ?transaction_id, "a request wasn't active any more (after transient error)");
        }
    }

    /// Marks a request popped with [`Self::peek_next_to_send`] and identified
    /// with the given transaction id as being wedged (and not being sent
    /// anymore), so it can be removed from the queue later.
    async fn mark_as_wedged(
        &self,
        transaction_id: &TransactionId,
        reason: QueueWedgeError,
    ) -> Result<(), RoomSendQueueStorageError> {
        // Keep the lock until we're done touching the storage.
        let mut guard = self.store.lock().await;
        if guard.being_sent.take(transaction_id).is_none() {
            error!(txn_id = ?transaction_id, "a request wasn't active any more (after permanent error)");
        }

        Ok(guard
            .client()?
            .state_store()
            .update_send_queue_request_status(&self.room_id, transaction_id, Some(reason))
            .await?)
    }

    /// Marks a request identified with the given transaction id as being now
    /// unwedged and adds it back to the queue.
    async fn mark_as_unwedged(
        &self,
        transaction_id: &TransactionId,
    ) -> Result<(), RoomSendQueueStorageError> {
        Ok(self
            .store
            .lock()
            .await
            .client()?
            .state_store()
            .update_send_queue_request_status(&self.room_id, transaction_id, None)
            .await?)
    }

    /// The transaction ids of the requests that were wedged for one kind of
    /// reason, each with the one of the event that people see.
    async fn wedged_requests(
        &self,
        kind: Kind<'_>,
    ) -> Result<Vec<(OwnedTransactionId, OwnedTransactionId)>, RoomSendQueueStorageError> {
        Ok(self
            .store
            .lock()
            .await
            .client()?
            .state_store()
            .load_send_queue_requests(&self.room_id)
            .await?
            .into_iter()
            .filter(|request| request.error.as_ref().is_some_and(kind))
            .map(|request| {
                let shown_as = match request.kind {
                    QueuedRequestKind::MediaUpload { related_to, .. } => related_to,
                    _ => request.transaction_id.clone(),
                };
                (request.transaction_id, shown_as)
            })
            .collect())
    }

    /// Not part of the upstream SDK: what is sent stays the first one in the
    /// queue as long as that can't be stored, and would be sent again right
    /// away. A file would be uploaded over and over while the disk is full.
    async fn mark_as_sent_however_long(
        &self,
        transaction_id: &TransactionId,
        parent_key: &SentRequestKey,
        is_dropping: &AtomicBool,
    ) -> Result<(), RoomSendQueueStorageError> {
        let mut wait = STORE_ERROR_BACKOFF;
        loop {
            match self.mark_as_sent(transaction_id, parent_key.clone()).await {
                Err(RoomSendQueueStorageError::ClientShuttingDown) => {
                    return Err(RoomSendQueueStorageError::ClientShuttingDown);
                }
                Err(error) if !is_dropping.load(Ordering::SeqCst) => {
                    warn!(txn_id = %transaction_id, "couldn't store that a request was sent, trying again: {error}");
                    matrix_sdk_common::sleep::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(30));
                }
                done => return done,
            }
        }
    }

    /// Marks a request pushed with [`Self::push`] and identified with the given
    /// transaction id as sent, by removing it from the local queue.
    async fn mark_as_sent(
        &self,
        transaction_id: &TransactionId,
        parent_key: SentRequestKey,
    ) -> Result<(), RoomSendQueueStorageError> {
        // Keep the lock until we're done touching the storage.
        let mut guard = self.store.lock().await;

        // It counts as being sent until that's stored: see
        // `mark_as_sent_however_long`.
        if !guard.being_sent.has(transaction_id) {
            error!(txn_id = ?transaction_id, "a request wasn't active any more (after successful send)");
        }

        let client = guard.client()?;
        let store = client.state_store();

        // Update all dependent requests.
        store
            .mark_dependent_queued_requests_as_ready(&self.room_id, transaction_id, parent_key)
            .await?;

        let removed = store.remove_send_queue_request(&self.room_id, transaction_id).await?;

        if !removed {
            warn!(txn_id = %transaction_id, "request marked as sent was missing from storage");
        }

        guard.being_sent.take(transaction_id);

        self.thumbnail_file_sizes.lock().remove(transaction_id);
        self.forget_tries(store, transaction_id).await;

        Ok(())
    }

    /// Cancel a sending command for an event that has been sent with
    /// [`Self::push`] with the given transaction id.
    ///
    /// Returns whether the given transaction has been effectively removed. If
    /// false, this either means that the transaction id was unrelated to this
    /// queue, or that the request was sent before we cancelled it.
    async fn cancel_event(
        &self,
        transaction_id: &TransactionId,
        reason: Option<String>,
    ) -> Result<bool, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;

        if guard.being_sent.has(transaction_id) {
            // Save the intent to redact the event.
            guard
                .client()?
                .state_store()
                .save_dependent_queued_request(
                    &self.room_id,
                    transaction_id,
                    ChildTransactionId::new(),
                    MilliSecondsSinceUnixEpoch::now(),
                    DependentQueuedRequestKind::RedactEventWithReason { reason },
                )
                .await?;

            return Ok(true);
        }

        let client = guard.client()?;
        self.drop_or_take_back(client.state_store(), transaction_id, reason).await
    }

    

    async fn forget_tries(&self, store: &DynStateStore, transaction_id: &TransactionId) {
        if cfg!(feature = "post-quantum")
            && let Err(err) = store.remove_custom_value(&tried_key(transaction_id)).await
        {
            warn!("couldn't forget that a request was tried: {err}");
        }
    }

    /// Whether the server can have an event that's still in the queue, because
    /// a try to send it ended without its answer.
    async fn may_be_on_server(
        &self,
        store: &DynStateStore,
        transaction_id: &TransactionId,
    ) -> Result<bool, RoomSendQueueStorageError> {
        Ok(cfg!(feature = "post-quantum")
            && store.get_custom_value(&tried_key(transaction_id)).await?.is_some())
    }

    /// Removes a request that is over from the queue.
    async fn remove(
        &self,
        transaction_id: &TransactionId,
    ) -> Result<bool, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();
        let removed = store.remove_send_queue_request(&self.room_id, transaction_id).await?;

        self.thumbnail_file_sizes.lock().remove(transaction_id);
        self.forget_tries(store, transaction_id).await;

        Ok(removed)
    }

    /// Removes a cancelled request from the queue. If the server may have the
    /// event, the queue takes it back there, as soon as it can.
    ///
    /// Returns whether the request was there.
    async fn drop_or_take_back(
        &self,
        store: &DynStateStore,
        transaction_id: &TransactionId,
        reason: Option<String>,
    ) -> Result<bool, RoomSendQueueStorageError> {
        self.thumbnail_file_sizes.lock().remove(transaction_id);

        // Not part of the upstream SDK, which forgets the event here.
        if self.may_be_on_server(store, transaction_id).await? {
            let requests = store.load_send_queue_requests(&self.room_id).await?;
            let request = requests.into_iter().find(|one| one.transaction_id == transaction_id);
            match request.map(|one| one.kind) {
                Some(QueuedRequestKind::Event { content, extra_content, .. }) => {
                    let content = upload::merge_extra_content(content, extra_content)?;
                    let request = QueuedRequestKind::TakeBack { content, reason };
                    store.update_send_queue_request(&self.room_id, transaction_id, request).await?;
                    store
                        .update_send_queue_request_status(&self.room_id, transaction_id, None)
                        .await?;
                    return Ok(true);
                }
                Some(QueuedRequestKind::TakeBack { .. }) => return Ok(false),
                _ => {}
            }
        }

        Ok(store.remove_send_queue_request(&self.room_id, transaction_id).await?)
    }

    /// Replace an event that has been sent with [`Self::push`] with the given
    /// transaction id, before it's been actually sent.
    ///
    /// Returns the new content of the local echo, with the extra content the
    /// event was queued with, if the given transaction has been effectively
    /// edited. If `None`, this either means that the transaction id was
    /// unrelated to this queue, or that the request was sent before we edited
    /// it.
    async fn replace_event(
        &self,
        transaction_id: &TransactionId,
        serializable: SerializableEventContent,
    ) -> Result<Option<SerializableEventContent>, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();

        // Only an event the user composed has content to replace: a redaction
        // or a reaction has nothing to put the new content into.
        let Some(request) =
            store.load_send_queue_requests(&self.room_id).await?.into_iter().find(|request| {
                request.transaction_id == transaction_id && is_own_event_request(request)
            })
        else {
            return Ok(None);
        };

        // Only the content is replaced: the extra content is stored apart
        // from it, and stays as it is.
        let mut kind = request.kind;
        let QueuedRequestKind::Event { content, extra_content, .. } = &mut kind else {
            return Ok(None);
        };

        let extra_content = extra_content.clone();
        let local_echo = upload::merge_extra_content(serializable.clone(), extra_content.clone())?;

        if guard.being_sent.has(transaction_id)
            // If the server has it already, it keeps the first words, whatever comes with the
            // same transaction ID.
            || self.may_be_on_server(store, transaction_id).await?
        {
            // Save the intent to edit the associated event.
            store
                .save_dependent_queued_request(
                    &self.room_id,
                    transaction_id,
                    ChildTransactionId::new(),
                    MilliSecondsSinceUnixEpoch::now(),
                    DependentQueuedRequestKind::EditEvent {
                        new_content: serializable,
                        extra_content,
                    },
                )
                .await?;

            // It was refused while the new words were written. Nothing would look at it again:
            // whoever changes it sees no "Try again" any more.
            if request.error.is_some() {
                store
                    .update_send_queue_request_status(&self.room_id, transaction_id, None)
                    .await?;
            }

            return Ok(Some(local_echo));
        }

        *content = serializable;

        let edited = store.update_send_queue_request(&self.room_id, transaction_id, kind).await?;

        Ok(edited.then_some(local_echo))
    }

    /// The sticky duration of the queued event `transaction_id`, if it is
    /// queued and sticky.
    #[cfg(feature = "unstable-msc4354")]
    async fn sticky_duration_of(
        &self,
        store: &DynStateStore,
        transaction_id: &TransactionId,
    ) -> Result<Option<StickyDurationMs>, RoomSendQueueStorageError> {
        let sticky_duration = store
            .load_send_queue_requests(&self.room_id)
            .await?
            .into_iter()
            .find(|request| request.transaction_id == *transaction_id)
            .and_then(|request| match request.kind {
                QueuedRequestKind::Event { sticky_duration, .. } => sticky_duration,
                _ => None,
            });

        Ok(sticky_duration)
    }

    /// Push requests (and dependents) to upload a media.
    ///
    /// See the module-level description for details of the whole processus.
    #[allow(clippy::too_many_arguments)]
    async fn push_media(
        &self,
        event: RoomMessageEventContent,
        content_type: Mime,
        send_event_txn: OwnedTransactionId,
        created_at: MilliSecondsSinceUnixEpoch,
        upload_file_txn: OwnedTransactionId,
        file_media_request: MediaRequestParameters,
        thumbnail: Option<QueueThumbnailInfo>,
        extra_content: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(), RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();

        // There's only a single media to be sent, so it has at most one
        // thumbnail.
        let thumbnail_file_sizes = vec![thumbnail.as_ref().map(|t| t.file_size)];

        let thumbnail_info = self
            .push_thumbnail_and_media_uploads(
                store,
                &content_type,
                send_event_txn.clone(),
                created_at,
                upload_file_txn.clone(),
                file_media_request,
                thumbnail,
            )
            .await?;

        // Push the dependent request for the event itself.
        store
            .save_dependent_queued_request(
                &self.room_id,
                &upload_file_txn,
                send_event_txn.clone().into(),
                created_at,
                DependentQueuedRequestKind::FinishUpload {
                    local_echo: Box::new(event),
                    file_upload: upload_file_txn.clone(),
                    thumbnail_info,
                    extra_content,
                },
            )
            .await?;

        self.thumbnail_file_sizes.lock().insert(send_event_txn, thumbnail_file_sizes);

        Ok(())
    }

    /// Push requests (and dependents) to upload a gallery.
    ///
    /// See the module-level description for details of the whole processus.
    #[cfg(feature = "unstable-msc4274")]
    #[allow(clippy::too_many_arguments)]
    async fn push_gallery(
        &self,
        event: RoomMessageEventContent,
        send_event_txn: OwnedTransactionId,
        created_at: MilliSecondsSinceUnixEpoch,
        item_queue_infos: Vec<GalleryItemQueueInfo>,
        extra_content: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(), RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();

        let mut finish_item_infos = Vec::with_capacity(item_queue_infos.len());
        let mut thumbnail_file_sizes = Vec::with_capacity(item_queue_infos.len());

        let Some((first, rest)) = item_queue_infos.split_first() else {
            return Ok(());
        };

        let GalleryItemQueueInfo {
            content_type,
            upload_file_txn,
            file_media_request,
            thumbnail,
            extra_content: item_extra_content,
        } = first;

        let thumbnail_info = self
            .push_thumbnail_and_media_uploads(
                store,
                content_type,
                send_event_txn.clone(),
                created_at,
                upload_file_txn.clone(),
                file_media_request.clone(),
                thumbnail.clone(),
            )
            .await?;

        finish_item_infos.push(FinishGalleryItemInfo {
            file_upload: upload_file_txn.clone(),
            thumbnail_info,
            extra_content: item_extra_content.clone(),
        });
        thumbnail_file_sizes.push(thumbnail.as_ref().map(|t| t.file_size));

        let mut last_upload_file_txn = upload_file_txn.clone();

        for item_queue_info in rest {
            let GalleryItemQueueInfo {
                content_type,
                upload_file_txn,
                file_media_request,
                thumbnail,
                extra_content: item_extra_content,
            } = item_queue_info;

            let thumbnail_info = if let Some(QueueThumbnailInfo {
                finish_upload_thumbnail_info: thumbnail_info,
                media_request_parameters: thumbnail_media_request,
                content_type: thumbnail_content_type,
                ..
            }) = thumbnail
            {
                let upload_thumbnail_txn = thumbnail_info.txn.clone();

                // Save the thumbnail upload request as a dependent request of
                // the last file upload.
                store
                    .save_dependent_queued_request(
                        &self.room_id,
                        &last_upload_file_txn,
                        upload_thumbnail_txn.clone().into(),
                        created_at,
                        DependentQueuedRequestKind::UploadFileOrThumbnail {
                            content_type: thumbnail_content_type.to_string(),
                            cache_key: thumbnail_media_request.clone(),
                            related_to: send_event_txn.clone(),
                            parent_is_thumbnail_upload: false,
                        },
                    )
                    .await?;

                last_upload_file_txn = upload_thumbnail_txn;

                Some(thumbnail_info)
            } else {
                None
            };

            // Save the file upload as a dependent request of the previous
            // upload.
            store
                .save_dependent_queued_request(
                    &self.room_id,
                    &last_upload_file_txn,
                    upload_file_txn.clone().into(),
                    created_at,
                    DependentQueuedRequestKind::UploadFileOrThumbnail {
                        content_type: content_type.to_string(),
                        cache_key: file_media_request.clone(),
                        related_to: send_event_txn.clone(),
                        parent_is_thumbnail_upload: thumbnail.is_some(),
                    },
                )
                .await?;

            finish_item_infos.push(FinishGalleryItemInfo {
                file_upload: upload_file_txn.clone(),
                thumbnail_info: thumbnail_info.cloned(),
                extra_content: item_extra_content.clone(),
            });
            thumbnail_file_sizes.push(thumbnail.as_ref().map(|t| t.file_size));

            last_upload_file_txn = upload_file_txn.clone();
        }

        // Push the request for the event itself as a dependent request of the
        // last file upload.
        store
            .save_dependent_queued_request(
                &self.room_id,
                &last_upload_file_txn,
                send_event_txn.clone().into(),
                created_at,
                DependentQueuedRequestKind::FinishGallery {
                    local_echo: Box::new(event),
                    item_infos: finish_item_infos,
                    extra_content,
                },
            )
            .await?;

        self.thumbnail_file_sizes.lock().insert(send_event_txn, thumbnail_file_sizes);

        Ok(())
    }

    /// If a thumbnail exists, pushes a [`QueuedRequestKind::MediaUpload`] to
    /// upload it and a [`DependentQueuedRequestKind::UploadFileOrThumbnail`] to
    /// upload the media itself. Otherwise, pushes a
    /// [`QueuedRequestKind::MediaUpload`] to upload the media directly.
    #[allow(clippy::too_many_arguments)]
    async fn push_thumbnail_and_media_uploads(
        &self,
        store: &DynStateStore,
        content_type: &Mime,
        send_event_txn: OwnedTransactionId,
        created_at: MilliSecondsSinceUnixEpoch,
        upload_file_txn: OwnedTransactionId,
        file_media_request: MediaRequestParameters,
        thumbnail: Option<QueueThumbnailInfo>,
    ) -> Result<Option<FinishUploadThumbnailInfo>, RoomSendQueueStorageError> {
        if let Some(QueueThumbnailInfo {
            finish_upload_thumbnail_info: thumbnail_info,
            media_request_parameters: thumbnail_media_request,
            content_type: thumbnail_content_type,
            ..
        }) = thumbnail
        {
            let upload_thumbnail_txn = thumbnail_info.txn.clone();

            // Save the thumbnail upload request.
            store
                .save_send_queue_request(
                    &self.room_id,
                    upload_thumbnail_txn.clone(),
                    created_at,
                    QueuedRequestKind::MediaUpload {
                        content_type: thumbnail_content_type.to_string(),
                        cache_key: thumbnail_media_request,
                        thumbnail_source: None, // the thumbnail has no thumbnails :)
                        related_to: send_event_txn.clone(),
                        #[cfg(feature = "unstable-msc4274")]
                        accumulated: vec![],
                    },
                    Self::LOW_PRIORITY,
                )
                .await?;

            // Save the file upload request as a dependent request of the
            // thumbnail upload.
            store
                .save_dependent_queued_request(
                    &self.room_id,
                    &upload_thumbnail_txn,
                    upload_file_txn.into(),
                    created_at,
                    DependentQueuedRequestKind::UploadFileOrThumbnail {
                        content_type: content_type.to_string(),
                        cache_key: file_media_request,
                        related_to: send_event_txn,
                        parent_is_thumbnail_upload: true,
                    },
                )
                .await?;

            Ok(Some(thumbnail_info))
        } else {
            // Save the file upload as its own request, not a dependent one.
            store
                .save_send_queue_request(
                    &self.room_id,
                    upload_file_txn,
                    created_at,
                    QueuedRequestKind::MediaUpload {
                        content_type: content_type.to_string(),
                        cache_key: file_media_request,
                        thumbnail_source: None,
                        related_to: send_event_txn,
                        #[cfg(feature = "unstable-msc4274")]
                        accumulated: vec![],
                    },
                    Self::LOW_PRIORITY,
                )
                .await?;

            Ok(None)
        }
    }

    /// Reacts to the given local echo of an event.
    #[instrument(skip(self))]
    async fn react(
        &self,
        transaction_id: &TransactionId,
        key: String,
        created_at: MilliSecondsSinceUnixEpoch,
    ) -> Result<Option<ChildTransactionId>, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();

        let requests = store.load_send_queue_requests(&self.room_id).await?;

        // If the target event has been already sent, or isn't something that
        // can be reacted to in the first place, abort immediately.
        if !requests
            .iter()
            .any(|item| item.transaction_id == transaction_id && is_own_event_request(item))
        {
            // We didn't find it as a queued request; try to find it as a
            // dependent queued request.
            let dependent_requests = store.load_dependent_queued_requests(&self.room_id).await?;
            if !dependent_requests
                .into_iter()
                .filter_map(|item| item.is_own_event().then_some(item.own_transaction_id))
                .any(|child_txn| *child_txn == *transaction_id)
            {
                // We didn't find it as either a request or a dependent request,
                // abort.
                return Ok(None);
            }
        }

        // Record the dependent request.
        let reaction_txn_id = ChildTransactionId::new();
        store
            .save_dependent_queued_request(
                &self.room_id,
                transaction_id,
                reaction_txn_id.clone(),
                created_at,
                DependentQueuedRequestKind::ReactEvent { key },
            )
            .await?;

        Ok(Some(reaction_txn_id))
    }

    /// Returns a list of the local echoes, that is, all the requests that we're
    /// about to send but that haven't been sent yet (or are being sent).
    /// The words that a message had before it was edited, if they may be on
    /// their way to the server already. Not part of the upstream SDK.
    #[cfg(feature = "post-quantum")]
    async fn words_on_their_way(
        &self,
        transaction_id: &TransactionId,
    ) -> Result<Option<SerializableEventContent>, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();
        let edited =
            store.load_dependent_queued_requests(&self.room_id).await?.into_iter().any(|dep| {
                &*dep.parent_transaction_id == transaction_id
                    && matches!(dep.kind, DependentQueuedRequestKind::EditEvent { .. })
            });
        if !edited {
            return Ok(None);
        }
        let all = store.load_send_queue_requests(&self.room_id).await?;
        Ok(all.into_iter().find(|one| &*one.transaction_id == transaction_id).and_then(|one| {
            match one.kind {
                QueuedRequestKind::Event { content, .. } => Some(content),
                _ => None,
            }
        }))
    }

    async fn local_echoes(
        &self,
        room: &RoomSendQueue,
    ) -> Result<Vec<LocalEcho>, RoomSendQueueStorageError> {
        let guard = self.store.lock().await;
        let client = guard.client()?;
        let store = client.state_store();

        let queued_requests = store.load_send_queue_requests(&self.room_id).await?;

        // Media upload requests aren't returned as echoes themselves (the media
        // event, represented as a dependent request, is), so carry their send
        // errors over to the dependent request's echo: a wedged upload wedges
        // the media event.
        let mut media_upload_errors: HashMap<OwnedTransactionId, QueueWedgeError> = queued_requests
            .iter()
            .filter_map(|queued| match queued.kind {
                QueuedRequestKind::MediaUpload { .. } => {
                    queued.error.clone().map(|error| (queued.transaction_id.clone(), error))
                }
                _ => None,
            })
            .collect();

        let dependent_requests = store.load_dependent_queued_requests(&self.room_id).await?;
        // The newest words of each event that was edited while the server may have it.
        let mut edits: HashMap<OwnedTransactionId, SerializableEventContent> = dependent_requests
            .iter()
            .filter_map(|dep| match &dep.kind {
                DependentQueuedRequestKind::EditEvent { new_content, .. } => {
                    Some((dep.parent_transaction_id.clone(), new_content.clone()))
                }
                _ => None,
            })
            .collect();

        let local_requests = queued_requests.into_iter().filter_map(|queued| {
            Some(LocalEcho {
                transaction_id: queued.transaction_id.clone(),
                content: match queued.kind {
                    QueuedRequestKind::Event { content, extra_content, .. } => {
                        let content = edits.remove(&queued.transaction_id).unwrap_or(content);
                        LocalEchoContent::Event {
                            serialized_event: upload::merge_extra_content(content, extra_content)
                                .ok()?,
                            send_handle: SendHandle {
                                queued: None,
                                room: room.clone(),
                                transaction_id: queued.transaction_id,
                                media_handles: vec![],
                                created_at: queued.created_at,
                            },
                            send_error: queued.error,
                        }
                    }

                    // For whoever cancelled it, it's gone.
                    QueuedRequestKind::TakeBack { .. } => return None,

                    QueuedRequestKind::MediaUpload { .. } => {
                        // Don't return uploaded medias as their own things; the
                        // accompanying event represented as a dependent request
                        // should be sufficient.
                        return None;
                    }

                    QueuedRequestKind::Redaction { redacts, reason } => {
                        LocalEchoContent::Redaction {
                            redacts,
                            reason,
                            send_handle: SendHandle {
                                queued: None,
                                room: room.clone(),
                                transaction_id: queued.transaction_id,
                                media_handles: vec![],
                                created_at: queued.created_at,
                            },
                            send_error: queued.error,
                        }
                    }
                },
            })
        });

        let reactions_and_medias =
            dependent_requests.into_iter().filter_map(|dep| match dep.kind {
                DependentQueuedRequestKind::EditEvent { .. }
                | DependentQueuedRequestKind::RedactEventWithReason { .. } => {
                    // TODO: reflect local redacts too?
                    None
                }

                DependentQueuedRequestKind::ReactEvent { key } => Some(LocalEcho {
                    transaction_id: dep.own_transaction_id.clone().into(),
                    content: LocalEchoContent::React {
                        key,
                        send_handle: SendHandle {
                            queued: None,
                            room: room.clone(),
                            transaction_id: dep.own_transaction_id.into(),
                            media_handles: vec![],
                            created_at: dep.created_at,
                        },
                        applies_to: dep.parent_transaction_id,
                    },
                }),

                DependentQueuedRequestKind::UploadFileOrThumbnail { .. } => {
                    // Don't reflect these: only the associated event is
                    // interesting to observers.
                    None
                }

                DependentQueuedRequestKind::FinishUpload {
                    local_echo,
                    file_upload,
                    thumbnail_info,
                    extra_content,
                } => {
                    let upload_thumbnail_txn = thumbnail_info.map(|info| info.txn);

                    // If one of the uploads wedged, the media event is wedged
                    // too.
                    let send_error = media_upload_errors.remove(&file_upload).or_else(|| {
                        upload_thumbnail_txn
                            .as_ref()
                            .and_then(|txn| media_upload_errors.remove(&**txn))
                    });

                    // Materialize as an event local echo.
                    Some(LocalEcho {
                        transaction_id: dep.own_transaction_id.clone().into(),
                        content: LocalEchoContent::Event {
                            serialized_event: upload::merge_extra_content(
                                SerializableEventContent::new(&(*local_echo).into()).ok()?,
                                extra_content,
                            )
                            .ok()?,
                            send_handle: SendHandle {
                                queued: None,
                                room: room.clone(),
                                transaction_id: dep.own_transaction_id.into(),
                                media_handles: vec![MediaHandles {
                                    upload_thumbnail_txn,
                                    upload_file_txn: file_upload,
                                }],
                                created_at: dep.created_at,
                            },
                            send_error,
                        },
                    })
                }

                #[cfg(feature = "unstable-msc4274")]
                DependentQueuedRequestKind::FinishGallery {
                    local_echo,
                    item_infos,
                    extra_content,
                } => {
                    // Materialize as an event local echo.
                    self.create_gallery_local_echo(
                        dep.own_transaction_id,
                        room,
                        dep.created_at,
                        local_echo,
                        item_infos,
                        extra_content,
                        &mut media_upload_errors,
                    )
                }
            });

        // Not part of the upstream SDK, which puts all media behind the events, whatever
        // was written first.
        let mut echoes = local_requests.chain(reactions_and_medias).collect::<Vec<_>>();
        echoes.sort_by_key(|echo| match &echo.content {
            LocalEchoContent::Event { send_handle, .. }
            | LocalEchoContent::Redaction { send_handle, .. } => Some(send_handle.created_at),
            LocalEchoContent::React { .. } => None,
        });
        // A reaction needs what it's for to be there.
        let first = echoes.partition_point(|echo| matches!(echo.content, LocalEchoContent::React { .. }));
        echoes.rotate_left(first);
        Ok(echoes)
    }

    /// Create a local echo for a gallery event.
    #[cfg(feature = "unstable-msc4274")]
    #[allow(clippy::too_many_arguments)]
    fn create_gallery_local_echo(
        &self,
        transaction_id: ChildTransactionId,
        room: &RoomSendQueue,
        created_at: MilliSecondsSinceUnixEpoch,
        local_echo: Box<RoomMessageEventContent>,
        item_infos: Vec<FinishGalleryItemInfo>,
        extra_content: Option<serde_json::Map<String, serde_json::Value>>,
        media_upload_errors: &mut HashMap<OwnedTransactionId, QueueWedgeError>,
    ) -> Option<LocalEcho> {
        // If any of the uploads wedged, the gallery event is wedged too.
        let send_error = item_infos.iter().find_map(|i| {
            media_upload_errors.remove(&i.file_upload).or_else(|| {
                i.thumbnail_info.as_ref().and_then(|info| media_upload_errors.remove(&*info.txn))
            })
        });

        Some(LocalEcho {
            transaction_id: transaction_id.clone().into(),
            content: LocalEchoContent::Event {
                serialized_event: upload::merge_extra_content(
                    SerializableEventContent::new(&(*local_echo).into()).ok()?,
                    upload::gallery_extra_content(
                        extra_content,
                        item_infos.iter().map(|item| item.extra_content.clone()),
                    ),
                )
                .ok()?,
                send_handle: SendHandle {
                    queued: None,
                    room: room.clone(),
                    transaction_id: transaction_id.into(),
                    media_handles: item_infos
                        .into_iter()
                        .map(|i| MediaHandles {
                            upload_thumbnail_txn: i.thumbnail_info.map(|info| info.txn),
                            upload_file_txn: i.file_upload,
                        })
                        .collect(),
                    created_at,
                },
                send_error,
            },
        })
    }

    /// Whether an edit or a reaction that waited for this event may go out now.
    /// `None` if that can't be said yet. Then it's tried again a little later.
    async fn may_go_to(&self, room: &Room, parent: &SentRequestKey) -> Option<bool> {
        let waits = self.changes_wait.lock().is_some_and(|until| until > Instant::now());
        let is_it = is_the_one_sent(room, parent, waits).await;
        match is_it {
            None if waits => (),
            None => *self.changes_wait.lock() = Some(Instant::now() + CHANGES_WAIT),
            Some(false) => warn!("the server names another event, so what waited for it stays"),
            Some(true) => (),
        }
        is_it
    }

    /// Try to apply a single dependent request, whether it's local or remote.
    ///
    /// This swallows errors that would retrigger every time if we retried
    /// applying the dependent request: invalid edit content, etc.
    ///
    /// Returns true if the dependent request has been sent (or should not be
    /// retried later).
    #[instrument(skip_all)]
    async fn try_apply_single_dependent_request(
        &self,
        client: &Client,
        dependent_request: DependentQueuedRequest,
        new_updates: &mut Vec<RoomSendQueueUpdate>,
    ) -> Result<bool, RoomSendQueueError> {
        let store = client.state_store();

        let parent_key = dependent_request.parent_key;

        match dependent_request.kind {
            DependentQueuedRequestKind::EditEvent { new_content, extra_content } => {
                if let Some(parent_key) = parent_key {
                    // The parent event has been sent, so send an edit event.
                    let room = client
                        .get_room(&self.room_id)
                        .ok_or(RoomSendQueueError::RoomDisappeared)?;
                    match self.may_go_to(&room, &parent_key).await {
                        Some(true) => (),
                        Some(false) => return Ok(true),
                        None => return Ok(false),
                    }

                    let Some(event_id) = parent_key.into_event_id() else {
                        return Err(RoomSendQueueError::StorageError(
                            RoomSendQueueStorageError::InvalidParentKey,
                        ));
                    };

                    // Check the event is one we know how to edit with an edit
                    // event.

                    // It must be deserializable…
                    let edited_content = match new_content.deserialize() {
                        Ok(AnyMessageLikeEventContent::RoomMessage(c)) => {
                            // Assume no relationships.
                            EditedContent::RoomMessage(c.into())
                        }

                        Ok(AnyMessageLikeEventContent::UnstablePollStart(c)) => {
                            let poll_start = c.poll_start().clone();
                            EditedContent::PollStart {
                                fallback_text: poll_start.question.text.clone(),
                                new_content: poll_start,
                            }
                        }

                        Ok(c) => {
                            warn!("Unsupported edit content type: {:?}", c.event_type());
                            return Ok(true);
                        }

                        Err(err) => {
                            warn!("Unable to deserialize: {err}");
                            return Ok(true);
                        }
                    };

                    // Not part of the upstream SDK: it isn't kept here now and then, and then the
                    // server is asked. Nothing new can be written in this room meanwhile.
                    let is_here = match client.event_cache() {
                        Some(event_cache) => match event_cache.room(&self.room_id).await {
                            Ok((cache, _handles)) => {
                                cache.find_event(&event_id).await.is_ok_and(|event| event.is_some())
                            }
                            Err(_) => false,
                        },
                        None => false,
                    };
                    if !is_here
                        && self.changes_wait.lock().is_some_and(|until| until > Instant::now())
                    {
                        return Ok(false);
                    }
                    let edit_event = room.make_edit_event(&event_id, edited_content);
                    let Ok(edit_event) = timeout(edit_event, MESSAGE_WITHIN).await else {
                        warn!("the message to edit didn't come, trying again later");
                        *self.changes_wait.lock() = Some(Instant::now() + CHANGES_WAIT);
                        return Ok(false);
                    };
                    *self.changes_wait.lock() = None;
                    let edit_event = match edit_event {
                        Ok(e) => e,
                        Err(err) => {
                            warn!("couldn't create edited event: {err}");
                            // Not part of the upstream SDK: without a connection the change waits.
                            let waits = matches!(
                                &err,
                                crate::room::edit::EditError::Fetch(err) if is_recoverable(err)
                            );
                            if waits {
                                *self.changes_wait.lock() = Some(Instant::now() + CHANGES_WAIT);
                            }
                            return Ok(!waits);
                        }
                    };

                    let mut edit_json = serde_json::to_value(&edit_event)
                        .map_err(RoomSendQueueStorageError::JsonSerialization)?;

                    // The extra content only goes in the new content: the top
                    // level is what push rules see, and an edit mustn't notify
                    // again.
                    if let Some(mut extra_content) = extra_content
                        && let Some(serde_json::Value::Object(edited)) =
                            edit_json.get_mut("m.new_content")
                    {
                        // The edit has its own relation and new content.
                        extra_content.remove("m.relates_to");
                        extra_content.remove("m.new_content");
                        upload::merge_missing_fields(edited, extra_content);
                    }

                    // Queue the edit event in the send queue 🧠.
                    let serializable = SerializableEventContent::from_raw(
                        Raw::from_json(
                            serde_json::value::to_raw_value(&edit_json)
                                .map_err(RoomSendQueueStorageError::JsonSerialization)?,
                        ),
                        edit_event.event_type().to_string(),
                    );

                    store
                        .save_send_queue_request(
                            &self.room_id,
                            dependent_request.own_transaction_id.clone().into(),
                            dependent_request.created_at,
                            serializable.clone().into(),
                            Self::HIGH_PRIORITY,
                        )
                        .await
                        .map_err(RoomSendQueueStorageError::StateStoreError)?;

                    // Not part of the upstream SDK: the event stands there with its
                    // first words again now, until this one is through as well.
                    let transaction_id: OwnedTransactionId =
                        dependent_request.own_transaction_id.into();
                    new_updates.push(RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                        transaction_id: transaction_id.clone(),
                        content: LocalEchoContent::Event {
                            serialized_event: serializable,
                            send_handle: SendHandle {
                                queued: None,
                                room: room.send_queue(),
                                transaction_id,
                                media_handles: vec![],
                                created_at: dependent_request.created_at,
                            },
                            send_error: None,
                        },
                    }));
                } else {
                    // The parent event is still local; update the local echo.
                    let parent_transaction_id = &dependent_request.parent_transaction_id;

                    if self.may_be_on_server(store, parent_transaction_id).await? {
                        // Its first words go first, and the edit after them.
                        return Ok(false);
                    }

                    let request = QueuedRequestKind::Event {
                        content: new_content,
                        extra_content,
                        #[cfg(feature = "unstable-msc4354")]
                        sticky_duration: self
                            .sticky_duration_of(store, parent_transaction_id)
                            .await?,
                    };

                    let edited = store
                        .update_send_queue_request(&self.room_id, parent_transaction_id, request)
                        .await
                        .map_err(RoomSendQueueStorageError::StateStoreError)?;

                    if !edited {
                        warn!("missing local echo upon dependent edit");
                    }
                }
            }

            DependentQueuedRequestKind::RedactEventWithReason { reason } => {
                if let Some(parent_key) = parent_key {
                    // The parent event has been sent; send a redaction.
                    let room = client
                        .get_room(&self.room_id)
                        .ok_or(RoomSendQueueError::RoomDisappeared)?;

                    // Ideally we'd use the send queue to send the redaction,
                    // but the protocol has changed the shape of a
                    // room.redaction after v11, so keep it simple and try once
                    // here.
                    let transaction_id = Some(dependent_request.own_transaction_id.into());
                    let result = match parent_key {
                        #[cfg(feature = "post-quantum")]
                        SentRequestKey::Event { event_id, event, .. } => {
                            if self.changes_wait.lock().is_some_and(|until| until > Instant::now())
                            {
                                return Ok(false);
                            }
                            let redact = redact_own_event(
                                &room,
                                &event_id,
                                &event,
                                reason.as_deref(),
                                transaction_id,
                            );
                            match timeout(redact, REDACTS_WITHIN).await {
                                Ok(result) => result,
                                Err(_) => {
                                    warn!("redacting a cancelled event takes too long");
                                    *self.changes_wait.lock() = Some(Instant::now() + CHANGES_WAIT);
                                    return Ok(false);
                                }
                            }
                        }
                        parent_key => {
                            let Some(event_id) = parent_key.into_event_id() else {
                                return Err(RoomSendQueueError::StorageError(
                                    RoomSendQueueStorageError::InvalidParentKey,
                                ));
                            };
                            room.redact(&event_id, reason.as_deref(), transaction_id)
                                .await
                                .map(|_| ())
                                .map_err(crate::Error::from)
                        }
                    };

                    if let Err(err) = result {
                        warn!("error when sending a redact for a cancelled event: {err}");
                        if !is_recoverable(&err) {
                            // Not any more in this room, for example.
                            return Ok(true);
                        }
                        *self.changes_wait.lock() = Some(Instant::now() + CHANGES_WAIT);
                        return Ok(false);
                    }
                } else {
                    // The parent event is still local (sending must have
                    // failed); redact the local echo.
                    let removed = self
                        .drop_or_take_back(store, &dependent_request.parent_transaction_id, reason)
                        .await?;

                    if !removed {
                        warn!("missing local echo upon dependent redact");
                    }
                }
            }

            DependentQueuedRequestKind::ReactEvent { key } => {
                if let Some(parent_key) = parent_key {
                    let room = client
                        .get_room(&self.room_id)
                        .ok_or(RoomSendQueueError::RoomDisappeared)?;
                    match self.may_go_to(&room, &parent_key).await {
                        Some(true) => (),
                        Some(false) => return Ok(true),
                        None => return Ok(false),
                    }

                    let Some(parent_event_id) = parent_key.into_event_id() else {
                        return Err(RoomSendQueueError::StorageError(
                            RoomSendQueueStorageError::InvalidParentKey,
                        ));
                    };

                    // Queue the reaction event in the send queue 🧠.
                    let react_event =
                        ReactionEventContent::new(Annotation::new(parent_event_id, key)).into();
                    let serializable = SerializableEventContent::from_raw(
                        Raw::new(&react_event)
                            .map_err(RoomSendQueueStorageError::JsonSerialization)?,
                        react_event.event_type().to_string(),
                    );

                    store
                        .save_send_queue_request(
                            &self.room_id,
                            dependent_request.own_transaction_id.into(),
                            dependent_request.created_at,
                            serializable.into(),
                            Self::HIGH_PRIORITY,
                        )
                        .await
                        .map_err(RoomSendQueueStorageError::StateStoreError)?;
                } else {
                    // Not applied yet, we should retry later => false.
                    return Ok(false);
                }
            }

            DependentQueuedRequestKind::UploadFileOrThumbnail {
                content_type,
                cache_key,
                related_to,
                parent_is_thumbnail_upload,
            } => {
                let Some(parent_key) = parent_key else {
                    // Not finished yet, we should retry later => false.
                    return Ok(false);
                };
                self.handle_dependent_file_or_thumbnail_upload(
                    client,
                    dependent_request.own_transaction_id.into(),
                    parent_key,
                    content_type,
                    cache_key,
                    related_to,
                    parent_is_thumbnail_upload,
                )
                .await?;
            }

            DependentQueuedRequestKind::FinishUpload {
                local_echo,
                file_upload,
                thumbnail_info,
                extra_content,
            } => {
                let Some(parent_key) = parent_key else {
                    // Not finished yet, we should retry later => false.
                    return Ok(false);
                };
                self.handle_dependent_finish_upload(
                    client,
                    dependent_request.own_transaction_id.into(),
                    dependent_request.created_at,
                    parent_key,
                    *local_echo,
                    file_upload,
                    thumbnail_info,
                    extra_content,
                    new_updates,
                )
                .await?;
            }

            #[cfg(feature = "unstable-msc4274")]
            DependentQueuedRequestKind::FinishGallery { local_echo, item_infos, extra_content } => {
                let Some(parent_key) = parent_key else {
                    // Not finished yet, we should retry later => false.
                    return Ok(false);
                };
                self.handle_dependent_finish_gallery_upload(
                    client,
                    dependent_request.own_transaction_id.into(),
                    parent_key,
                    *local_echo,
                    item_infos,
                    extra_content,
                    new_updates,
                )
                .await?;
            }
        }

        Ok(true)
    }

    #[instrument(skip(self))]
    async fn apply_dependent_requests(
        &self,
        new_updates: &mut Vec<RoomSendQueueUpdate>,
    ) -> Result<(), RoomSendQueueError> {
        let guard = self.store.lock().await;

        let client = guard.client()?;
        let store = client.state_store();

        let dependent_requests = store
            .load_dependent_queued_requests(&self.room_id)
            .await
            .map_err(RoomSendQueueStorageError::StateStoreError)?;

        let num_initial_dependent_requests = dependent_requests.len();
        if num_initial_dependent_requests == 0 {
            // Returning early here avoids a bit of useless logging.
            return Ok(());
        }

        let canonicalized_dependent_requests = canonicalize_dependent_requests(&dependent_requests);

        // Get rid of the all non-canonical dependent events.
        for original in &dependent_requests {
            if !canonicalized_dependent_requests
                .iter()
                .any(|canonical| canonical.own_transaction_id == original.own_transaction_id)
            {
                store
                    .remove_dependent_queued_request(&self.room_id, &original.own_transaction_id)
                    .await
                    .map_err(RoomSendQueueStorageError::StateStoreError)?;
            }
        }

        let mut num_dependent_requests = canonicalized_dependent_requests.len();

        debug!(
            num_dependent_requests,
            num_initial_dependent_requests, "starting handling of dependent requests"
        );

        for dependent in canonicalized_dependent_requests {
            let dependent_id = dependent.own_transaction_id.clone();

            // Not part of the upstream SDK: another lane can be sending the event
            // right now, and nobody knows yet whether it gets through. What changes
            // or takes back the local echo in that moment would be lost with it.
            if dependent.parent_key.is_none()
                && guard.being_sent.has(&dependent.parent_transaction_id)
            {
                continue;
            }

            match self.try_apply_single_dependent_request(&client, dependent, new_updates).await {
                Ok(should_remove) => {
                    if should_remove {
                        // The dependent request has been successfully applied,
                        // forget about it.
                        store
                            .remove_dependent_queued_request(&self.room_id, &dependent_id)
                            .await
                            .map_err(RoomSendQueueStorageError::StateStoreError)?;

                        num_dependent_requests -= 1;
                    }
                }

                Err(err) => {
                    warn!("error when applying single dependent request: {err}");
                }
            }
        }

        debug!(
            leftover_dependent_requests = num_dependent_requests,
            "stopped handling dependent request"
        );

        Ok(())
    }

    /// Remove a single dependent request from storage.
    async fn remove_dependent_send_queue_request(
        &self,
        dependent_event_id: &ChildTransactionId,
    ) -> Result<bool, RoomSendQueueStorageError> {
        Ok(self
            .store
            .lock()
            .await
            .client()?
            .state_store()
            .remove_dependent_queued_request(&self.room_id, dependent_event_id)
            .await?)
    }
}

#[cfg(feature = "unstable-msc4274")]
/// Metadata needed for pushing gallery item uploads onto the send queue.
struct GalleryItemQueueInfo {
    content_type: Mime,
    upload_file_txn: OwnedTransactionId,
    file_media_request: MediaRequestParameters,
    thumbnail: Option<QueueThumbnailInfo>,
    extra_content: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The content of a local echo.
#[derive(Clone, Debug)]
pub enum LocalEchoContent {
    /// The local echo contains an actual event ready to display.
    Event {
        /// Content of the event itself (along with its type) that we are about
        /// to send.
        serialized_event: SerializableEventContent,
        /// A handle to manipulate the sending of the associated event.
        send_handle: SendHandle,
        /// Whether trying to send this local echo failed in the past with an
        /// unrecoverable error (see [`SendQueueRoomError::is_recoverable`]).
        send_error: Option<QueueWedgeError>,
    },

    /// A local echo has been reacted to.
    React {
        /// The key with which the local echo has been reacted to.
        key: String,
        /// A handle to manipulate the sending of the reaction.
        send_handle: SendHandle,
        /// The local echo which has been reacted to.
        applies_to: OwnedTransactionId,
    },

    /// A local echo of a redaction event.
    Redaction {
        /// The ID of the redacted event.
        redacts: OwnedEventId,
        /// The reason for the event being redacted.
        reason: Option<String>,
        /// A handle to manipulate the sending of the associated event.
        send_handle: SendHandle,
        /// Whether trying to send this local echo failed in the past with an
        /// unrecoverable error (see [`SendQueueRoomError::is_recoverable`]).
        send_error: Option<QueueWedgeError>,
    },
}

/// A local representation for a request that hasn't been sent yet to the user's
/// homeserver.
#[derive(Clone, Debug)]
pub struct LocalEcho {
    /// Transaction id used to identify the associated request.
    pub transaction_id: OwnedTransactionId,
    /// The content for the local echo.
    pub content: LocalEchoContent,
}

/// An update to a room send queue, observable with
/// [`RoomSendQueue::subscribe`].
#[derive(Clone, Debug)]
pub enum RoomSendQueueUpdate {
    /// A new local event is being sent.
    ///
    /// There's been a user query to create this event. It is being sent to the
    /// server.
    NewLocalEvent(LocalEcho),

    /// A local event that hadn't been sent to the server yet has been cancelled
    /// before sending.
    CancelledLocalEvent {
        /// Transaction id used to identify this event.
        transaction_id: OwnedTransactionId,
    },

    /// A local event's content has been replaced with something else.
    ReplacedLocalEvent {
        /// Transaction id used to identify this event.
        transaction_id: OwnedTransactionId,

        /// The new content replacing the previous one.
        new_content: SerializableEventContent,
    },

    /// An error happened when an event was being sent.
    ///
    /// The event has not been removed from the queue. A recoverable error
    /// disables the room's send queue, which must then be manually re-enabled;
    /// an unrecoverable one wedges the request until it's unwedged or aborted;
    /// the ones after it are sent all the same.
    SendError {
        /// Transaction id used to identify this event.
        transaction_id: OwnedTransactionId,
        /// Error received while sending the event.
        error: Arc<crate::Error>,
        /// Whether the error is considered recoverable or not.
        ///
        /// An error that's recoverable will disable the room's send queue,
        /// while an unrecoverable error will be parked, until it's retried or
        /// aborted.
        is_recoverable: bool,
    },

    /// The event has been unwedged and sending is now being retried.
    RetryEvent {
        /// Transaction id used to identify this event.
        transaction_id: OwnedTransactionId,
    },

    /// The event has been sent to the server, and the query returned
    /// successfully.
    SentEvent {
        /// Transaction id used to identify this event.
        transaction_id: OwnedTransactionId,
        /// Received event id from the send response.
        event_id: OwnedEventId,
    },

    /// A media upload (consisting of a file and possibly a thumbnail) has made
    /// progress.
    MediaUpload {
        /// The media event this uploaded media relates to.
        related_to: OwnedTransactionId,

        /// The final media source for the file if it has finished uploading.
        file: Option<MediaSource>,

        /// The index of the media within the transaction. A file and its
        /// thumbnail share the same index. Will always be 0 for non-gallery
        /// media uploads.
        index: u64,

        /// The combined upload progress across the file and, if existing, its
        /// thumbnail. For gallery uploads, the progress is reported per indexed
        /// gallery item.
        progress: AbstractProgress,
    },
}

/// A [`RoomSendQueueUpdate`] with an associated [`OwnedRoomId`].
///
/// This is used by [`SendQueue::subscribe`] to get a single channel to receive
/// updates for all [`RoomSendQueue`]s.
#[derive(Clone, Debug)]
pub struct SendQueueUpdate {
    /// The room where the update happened.
    pub room_id: OwnedRoomId,

    /// The update for this room.
    pub update: RoomSendQueueUpdate,
}

/// An error triggered by the send queue module.
#[derive(Debug, thiserror::Error)]
pub enum RoomSendQueueError {
    /// The room isn't in the joined state.
    #[error("the room isn't in the joined state")]
    RoomNotJoined,

    /// The room is missing from the client.
    ///
    /// This happens only whenever the client is shutting down.
    #[error("the room is now missing from the client")]
    RoomDisappeared,

    /// Error coming from storage.
    #[error(transparent)]
    StorageError(#[from] RoomSendQueueStorageError),

    /// The attachment event failed to be created.
    #[error("the attachment event could not be created")]
    FailedToCreateAttachment,

    /// The target of an [`RoomSendQueue::edit_with_attachment`] can't be
    /// edited with a new attachment.
    #[error(transparent)]
    Edit(#[from] crate::room::edit::EditError),

    /// The gallery contains no items.
    #[cfg(feature = "unstable-msc4274")]
    #[error("the gallery contains no items")]
    EmptyGallery,

    /// The gallery event failed to be created.
    #[cfg(feature = "unstable-msc4274")]
    #[error("the gallery event could not be created")]
    FailedToCreateGallery,
}

/// An error triggered by the send queue storage.
#[derive(Debug, thiserror::Error)]
pub enum RoomSendQueueStorageError {
    /// Error caused by the state store.
    #[error(transparent)]
    StateStoreError(#[from] StoreError),

    /// Error caused by the event cache store.
    #[error(transparent)]
    EventCacheStoreError(#[from] EventCacheStoreError),

    /// Error caused by the event cache store.
    #[error(transparent)]
    MediaStoreError(#[from] MediaStoreError),

    /// Error caused when attempting to get a handle on the event cache store.
    #[error(transparent)]
    LockError(#[from] CrossProcessLockError),

    /// Error caused when (de)serializing into/from json.
    #[error(transparent)]
    JsonSerialization(#[from] serde_json::Error),

    /// A parent key was expected to be of a certain type, and it was another
    /// type instead.
    #[error("a dependent event had an invalid parent key type")]
    InvalidParentKey,

    /// The client is shutting down.
    #[error("The client is shutting down.")]
    ClientShuttingDown,

    /// An operation not implemented on a send handle.
    #[error("This operation is not implemented for media uploads")]
    OperationNotImplementedYet,

    /// Trying to edit a media caption for something that's not a media.
    #[error("Can't edit a media caption when the underlying event isn't a media")]
    InvalidMediaCaptionEdit,
}

/// Extra transaction IDs useful during an upload.
#[derive(Clone, Debug)]
struct MediaHandles {
    /// Transaction id used when uploading the thumbnail.
    ///
    /// Optional because a media can be uploaded without a thumbnail.
    upload_thumbnail_txn: Option<OwnedTransactionId>,

    /// Transaction id used when uploading the media itself.
    upload_file_txn: OwnedTransactionId,
}

/// Future returned by [`RoomSendQueue::send`].
#[allow(missing_debug_implementations)]
pub struct SendEvent<'a> {
    queue: &'a RoomSendQueue,
    content: AnyMessageLikeEventContent,
    extra_content: Option<serde_json::Map<String, serde_json::Value>>,
    #[cfg(feature = "unstable-msc4354")]
    sticky_duration: Option<StickyDurationMs>,
}

impl<'a> SendEvent<'a> {
    /// Merge additional top-level fields into the outgoing event's content.
    ///
    /// The event's own fields take precedence on conflicts. The additional
    /// fields stay with the event if it is edited before it is sent.
    pub fn with_extra_content(
        mut self,
        extra_content: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        self.extra_content = Some(extra_content);
        self
    }

    /// Send the event as a sticky event for `duration`, clamped to one hour.
    ///
    /// Note that if the homeserver doesn't support sticky events, it will
    /// ignore the duration and send the event unsticky. Server support can
    /// be checked with [`Client::supports_sticky_events`].
    #[cfg(feature = "unstable-msc4354")]
    pub fn with_sticky_duration(mut self, duration: Duration) -> Self {
        self.sticky_duration = Some(sticky_duration_ms(duration));
        self
    }
}

impl<'a> IntoFuture for SendEvent<'a> {
    type Output = Result<SendHandle, RoomSendQueueError>;
    boxed_into_future!(extra_bounds: 'a);

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let serialized = SerializableEventContent::new(&self.content)
                .map_err(RoomSendQueueStorageError::JsonSerialization)?;
            self.queue
                .send_serialized(
                    serialized,
                    self.extra_content,
                    #[cfg(feature = "unstable-msc4354")]
                    self.sticky_duration,
                )
                .await
        })
    }
}

/// Whether something waited so long, for a connection or its file, that others
/// can have written meanwhile. A clock that was put back says nothing.
fn waited(since: MilliSecondsSinceUnixEpoch, now: MilliSecondsSinceUnixEpoch) -> bool {
    const SOON: u64 = 10_000;
    u64::from(now.get()).saturating_sub(since.get().into()) > SOON
}

/// Says inside the encryption that this went out later than it was written.
/// Its sender hasn't seen what came just before it then.
fn went_out_late(
    event: Raw<AnyMessageLikeEventContent>,
) -> Result<Raw<AnyMessageLikeEventContent>, crate::Error> {
    let mut content: serde_json::Map<String, serde_json::Value> =
        event.deserialize_as_unchecked()?;
    content.insert("io.github.orion2809.late".to_owned(), true.into());
    Ok(Raw::new(&content)?.cast_unchecked())
}

/// Future returned by [`RoomSendQueue::send_raw`].
#[allow(missing_debug_implementations)]
pub struct SendRawEvent<'a> {
    queue: &'a RoomSendQueue,
    content: SerializableEventContent,
    #[cfg(feature = "unstable-msc4354")]
    sticky_duration: Option<StickyDurationMs>,
}

impl SendRawEvent<'_> {
    /// Send the event as a sticky event for `duration`, clamped to one hour.
    ///
    /// Note that if the homeserver doesn't support sticky events, it will
    /// ignore the duration and send the event unsticky. Server support can
    /// be checked with [`Client::supports_sticky_events`].
    #[cfg(feature = "unstable-msc4354")]
    pub fn with_sticky_duration(mut self, duration: Duration) -> Self {
        self.sticky_duration = Some(sticky_duration_ms(duration));
        self
    }
}

impl<'a> IntoFuture for SendRawEvent<'a> {
    type Output = Result<SendHandle, RoomSendQueueError>;
    boxed_into_future!(extra_bounds: 'a);

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.queue
                .send_serialized(
                    self.content,
                    None,
                    #[cfg(feature = "unstable-msc4354")]
                    self.sticky_duration,
                )
                .await
        })
    }
}

/// A handle to manipulate an event that was scheduled to be sent to a room.
///
/// The event may be a room message, a media upload, a redaction or a reaction;
/// [`Self::edit`] and [`Self::react`] only apply to the first two, and return
/// `false`/`None` for the others.
#[derive(Clone)]
pub struct SendHandle {
    /// Link to the send queue used to send this request.
    room: RoomSendQueue,

    /// Transaction id used for the sent request.
    ///
    /// If this is a media upload, this is the "main" transaction id, i.e. the
    /// one used to send the event, and that will be seen by observers.
    transaction_id: OwnedTransactionId,

    /// Additional handles for a media upload.
    media_handles: Vec<MediaHandles>,

    /// The time at which the event to be sent has been created.
    pub created_at: MilliSecondsSinceUnixEpoch,

    /// Not part of the upstream SDK: what is queued, with everything in it that
    /// no type knows. Only an echo in a timeline has it.
    pub queued: Option<Raw<AnyMessageLikeEventContent>>,
}

// What is queued isn't encrypted, and timeline items go into logs.
impl std::fmt::Debug for SendHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendHandle")
            .field("room", &self.room)
            .field("transaction_id", &self.transaction_id)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

impl SendHandle {
    /// Creates a new [`SendHandle`].
    #[cfg(test)]
    pub(crate) fn new(
        room: RoomSendQueue,
        transaction_id: OwnedTransactionId,
        created_at: MilliSecondsSinceUnixEpoch,
    ) -> Self {
        Self { room, transaction_id, media_handles: vec![], created_at, queued: None }
    }

    /// The words that this message had before it was edited, if they may be on
    /// their way to the server already: it comes back with those, and the edit
    /// follows a moment later. Not part of the upstream SDK.
    #[cfg(feature = "post-quantum")]
    pub async fn words_on_their_way(&self) -> Option<SerializableEventContent> {
        let words = self.room.inner.queue.words_on_their_way(&self.transaction_id).await;
        words
            .inspect_err(|error| warn!("couldn't look for an edit that waits: {error}"))
            .ok()
            .flatten()
    }

    /// Returns the [`TransactionId`] used for sending the associated event.
    pub fn transaction_id(&self) -> &TransactionId {
        &self.transaction_id
    }

    fn nyi_for_uploads(&self) -> Result<(), RoomSendQueueStorageError> {
        if !self.media_handles.is_empty() {
            Err(RoomSendQueueStorageError::OperationNotImplementedYet)
        } else {
            Ok(())
        }
    }

    /// Aborts the sending of the event, if it wasn't sent yet.
    ///
    /// Returns true if the sending could be aborted, false if not (i.e. the
    /// event had already been sent).
    pub async fn abort(&self) -> Result<bool, RoomSendQueueStorageError> {
        self.abort_with_reason(None).await
    }

    /// Aborts the sending of the event, if it wasn't sent yet, with an optional
    /// reason.
    ///
    /// If the event was being sent when the abort was requested and the send
    /// succeeds, the event is redacted server-side; the given reason is applied
    /// to that redaction. It is unused in every other case (the local echo is
    /// simply dropped).
    ///
    /// Returns true if the sending could be aborted, false if not (i.e. the
    /// event had already been sent).
    #[instrument(skip(self), fields(room_id = %self.room.inner.room.room_id(), txn_id = %self.transaction_id))]
    pub async fn abort_with_reason(
        &self,
        reason: Option<String>,
    ) -> Result<bool, RoomSendQueueStorageError> {
        trace!("received an abort request");

        let queue = &self.room.inner.queue;

        for handles in &self.media_handles {
            if queue.abort_upload(&self.transaction_id, handles).await? {
                // Wake up the queue, in case it was blocked on this request
                // being wedged.
                self.room.inner.notifier.notify_one();

                // Propagate a cancelled update.
                self.room.send_update(RoomSendQueueUpdate::CancelledLocalEvent {
                    transaction_id: self.transaction_id.clone(),
                });

                return Ok(true);
            }

            // If it failed, it means the sending of the event is not a
            // dependent request anymore. Fall back to the regular code path
            // below, that handles aborting sending of an event.
        }

        // A reaction is queued as a dependent request of the event it applies
        // to, so it has no entry in the main queue as long as that
        // event hasn't been sent.
        let aborted =
            queue.remove_dependent_send_queue_request(&self.transaction_id.clone().into()).await?
                || queue.cancel_event(&self.transaction_id, reason).await?;

        if aborted {
            trace!("successful abort");

            // Wake up the queue, in case it was blocked on this request being
            // wedged.
            self.room.inner.notifier.notify_one();

            // Propagate a cancelled update too.
            self.room.send_update(RoomSendQueueUpdate::CancelledLocalEvent {
                transaction_id: self.transaction_id.clone(),
            });

            Ok(true)
        } else {
            debug!("local echo didn't exist anymore, can't abort");
            Ok(false)
        }
    }

    /// Edits the content of a local echo with a raw event content.
    ///
    /// Returns true if the event to be sent was replaced, false if not (i.e.
    /// the event had already been sent).
    ///
    /// This method should not be used for editing sticky events. Sticky events
    /// are collected in an ephemeral map. Entries in that map need to be
    /// updated by sending a replacing sticky event with updated content,
    /// not by using an `m.replace` relation. Nevertheless, this method
    /// applies edits of an _unsent_ sticky event on the queued event
    /// directly because it is safe to do so. If, however, the event has
    /// already been sent, the edit will be sent as an unsticky event.
    #[instrument(skip(self, new_content), fields(room_id = %self.room.inner.room.room_id(), txn_id = %self.transaction_id))]
    pub async fn edit_raw(
        &self,
        new_content: Raw<AnyMessageLikeEventContent>,
        event_type: String,
    ) -> Result<bool, RoomSendQueueStorageError> {
        trace!("received an edit request");
        self.nyi_for_uploads()?;

        let serializable = SerializableEventContent::from_raw(new_content, event_type);

        if let Some(new_content) =
            self.room.inner.queue.replace_event(&self.transaction_id, serializable).await?
        {
            trace!("successful edit");

            // Wake up the queue, in case the room was asleep before the edit.
            self.room.inner.notifier.notify_one();

            // Propagate a replaced update too.
            self.room.send_update(RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: self.transaction_id.clone(),
                new_content,
            });

            Ok(true)
        } else {
            debug!("local echo doesn't exist anymore, can't edit");
            Ok(false)
        }
    }

    /// Edits the content of a local echo with an event content.
    ///
    /// Returns true if the event to be sent was replaced, false if not (i.e.
    /// the event had already been sent).
    ///
    /// This method should not be used for editing sticky events. Sticky events
    /// are collected in an ephemeral map. Entries in that map need to be
    /// updated by sending a replacing sticky event with updated content,
    /// not by using an `m.replace` relation. Nevertheless, this method
    /// applies edits of an _unsent_ sticky event on the queued event
    /// directly because it is safe to do so. If, however, the event has
    /// already been sent, the edit will be sent as an unsticky event.
    pub async fn edit(
        &self,
        new_content: AnyMessageLikeEventContent,
    ) -> Result<bool, RoomSendQueueStorageError> {
        self.edit_raw(
            Raw::new(&new_content).map_err(RoomSendQueueStorageError::JsonSerialization)?,
            new_content.event_type().to_string(),
        )
        .await
    }

    /// Edits the content of a local echo with a media caption.
    ///
    /// Will fail if the event to be sent, represented by this send handle,
    /// wasn't a media.
    pub async fn edit_media_caption(
        &self,
        caption: Option<String>,
        formatted_caption: Option<FormattedBody>,
        mentions: Option<Mentions>,
    ) -> Result<bool, RoomSendQueueStorageError> {
        if let Some(new_content) = self
            .room
            .inner
            .queue
            .edit_media_caption(&self.transaction_id, caption, formatted_caption, mentions)
            .await?
        {
            trace!("successful edit of media caption");

            // Wake up the queue, in case the room was asleep before the edit.
            self.room.inner.notifier.notify_one();

            // Propagate a replaced update too.
            self.room.send_update(RoomSendQueueUpdate::ReplacedLocalEvent {
                transaction_id: self.transaction_id.clone(),
                new_content,
            });

            Ok(true)
        } else {
            debug!("local echo doesn't exist anymore, can't edit media caption");
            Ok(false)
        }
    }

    /// Unwedge the local echo associated to this [`SendHandle`] and try to
    /// resend it.
    pub async fn unwedge(&self) -> Result<(), RoomSendQueueError> {
        let room = &self.room.inner;

        // If we have media handles, try to unwedge them.
        //
        // It's fine to always do it to _all_ the transaction IDs at once,
        // because only one of the three requests will be active at the same
        // time, i.e. only one entry will be updated in the store. The other two
        // are either done, or dependent requests.

        for handles in &self.media_handles {
            room.queue
                .mark_as_unwedged(&handles.upload_file_txn)
                .await
                .map_err(RoomSendQueueError::StorageError)?;

            if let Some(txn) = &handles.upload_thumbnail_txn {
                room.queue.mark_as_unwedged(txn).await.map_err(RoomSendQueueError::StorageError)?;
            }
        }

        self.room.unwedge_request(&self.transaction_id, &self.transaction_id).await
    }

    /// Send a reaction to the event as soon as it's sent.
    ///
    /// If returning `Ok(None)`; this means the reaction couldn't be sent
    /// because the event is already a remote one.
    #[instrument(skip(self), fields(room_id = %self.room.inner.room.room_id(), txn_id = %self.transaction_id))]
    pub async fn react(
        &self,
        key: String,
    ) -> Result<Option<SendHandle>, RoomSendQueueStorageError> {
        trace!("received an intent to react");

        let created_at = MilliSecondsSinceUnixEpoch::now();
        if let Some(reaction_txn_id) =
            self.room.inner.queue.react(&self.transaction_id, key.clone(), created_at).await?
        {
            trace!("successfully queued react");

            // Wake up the queue, in case the room was asleep before the
            // sending.
            self.room.inner.notifier.notify_one();

            // Propagate a new local event.
            let send_handle = SendHandle {
                queued: None,
                room: self.room.clone(),
                transaction_id: reaction_txn_id.clone().into(),
                media_handles: vec![],
                created_at,
            };

            self.room.send_update(RoomSendQueueUpdate::NewLocalEvent(LocalEcho {
                // Note: we do want to use the `txn_id` we're going to use for
                // the reaction, not the one for the event we're reacting to.
                transaction_id: reaction_txn_id.into(),
                content: LocalEchoContent::React {
                    key,
                    send_handle: send_handle.clone(),
                    applies_to: self.transaction_id.clone(),
                },
            }));

            Ok(Some(send_handle))
        } else {
            debug!("local echo doesn't exist anymore, can't react");
            Ok(None)
        }
    }
}

/// Whether a queued request is an event the user composed, as opposed to a
/// redaction or a reaction.
///
/// A reaction is queued as a dependent request at first, but graduates into a
/// request of its own, under the same transaction id, once the event it
/// applies to has been sent; so being an event is not enough to tell the two
/// apart.
fn is_own_event_request(request: &QueuedRequest) -> bool {
    request.as_event().is_some_and(|content| {
        TimelineEventType::from(content.raw().1) != TimelineEventType::Reaction
    })
}

/// From a given source of [`DependentQueuedRequest`], return only the most
/// meaningful, i.e. the ones that wouldn't be overridden after applying the
/// others.
fn canonicalize_dependent_requests(
    dependent: &[DependentQueuedRequest],
) -> Vec<DependentQueuedRequest> {
    let mut by_txn = HashMap::<OwnedTransactionId, Vec<&DependentQueuedRequest>>::new();

    for d in dependent {
        let prevs = by_txn.entry(d.parent_transaction_id.clone()).or_default();

        if prevs.iter().any(|prev| {
            matches!(prev.kind, DependentQueuedRequestKind::RedactEventWithReason { .. })
        }) {
            // The parent event has already been flagged for redaction, don't
            // consider the other dependent events.
            continue;
        }

        match &d.kind {
            DependentQueuedRequestKind::EditEvent { .. } => {
                // Replace any previous edit with this one.
                if let Some(prev_edit) = prevs
                    .iter_mut()
                    .find(|prev| matches!(prev.kind, DependentQueuedRequestKind::EditEvent { .. }))
                {
                    *prev_edit = d;
                } else {
                    prevs.insert(0, d);
                }
            }

            DependentQueuedRequestKind::UploadFileOrThumbnail { .. }
            | DependentQueuedRequestKind::FinishUpload { .. }
            | DependentQueuedRequestKind::ReactEvent { .. } => {
                // These requests can't be canonicalized, push them as is.
                prevs.push(d);
            }

            #[cfg(feature = "unstable-msc4274")]
            DependentQueuedRequestKind::FinishGallery { .. } => {
                // This request can't be canonicalized, push it as is.
                prevs.push(d);
            }

            DependentQueuedRequestKind::RedactEventWithReason { .. } => {
                // Remove every other dependent action.
                prevs.clear();
                prevs.push(d);
            }
        }
    }

    by_txn.into_values().flat_map(|entries| entries.into_iter().cloned()).collect()
}

/// When the server got what it has just taken. The copy that is kept here isn't
/// replaced by the server's, so with the time of a clock that is wrong it would
/// disappear too early or too late.
fn sent_at() -> MilliSecondsSinceUnixEpoch {
    #[cfg(feature = "post-quantum")]
    return crate::server_clock::there();
    #[cfg(not(feature = "post-quantum"))]
    MilliSecondsSinceUnixEpoch::now()
}

fn build_timeline_event(
    event_id: &EventId,
    now: UInt,
    sender: &UserId,
    event_type: &str,
    content: Box<serde_json::value::RawValue>,
) -> serde_json::Value {
    serde_json::json!({
        "event_id": event_id,
        "origin_server_ts": now,
        "sender": sender,
        "type": event_type,
        "content": content
    })
}

fn build_redaction_event(
    event_id: &EventId,
    now: UInt,
    sender: &UserId,
    redacts: &EventId,
    reason: Option<&str>,
    content_field_redacts: bool,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "event_id": event_id,
        "origin_server_ts": now,
        "sender": sender,
        "type": TimelineEventType::RoomRedaction,
        "content": {},
    });

    if content_field_redacts {
        event["content"]["redacts"] = redacts.to_string().into();
    } else {
        event["redacts"] = redacts.to_string().into();
    }

    if let Some(reason) = reason {
        event["content"]["reason"] = reason.into();
    }

    event
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::{assert_matches, sync::Arc, time::Duration};

    use eyeball::SharedObservable;
    use matrix_sdk_base::store::{
        ChildTransactionId, DependentQueuedRequest, DependentQueuedRequestKind, QueueWedgeError,
        SerializableEventContent,
    };
    use matrix_sdk_test::{JoinedRoomBuilder, SyncResponseBuilder, TestRoom, User, async_test};
    use ruma::{
        MilliSecondsSinceUnixEpoch, TransactionId, UInt,
        api::error::{DeserializationError, FromHttpResponseError, UnknownTokenErrorData},
        event_id,
        events::{AnyMessageLikeEventContent, room::message::RoomMessageEventContent},
    };
    use strass::assert_let;

    use super::{
        Lane, Next, Raw, RoomSendQueueUpdate, SentRequestKey, TRY_AGAIN, build_redaction_event, build_timeline_event,
        canonicalize_dependent_requests, is_recoverable, says_the_same, while_it_moves,
    };
    use crate::{
        SessionChange, TransmissionProgress,
        test_utils::{client::MockClientBuilder, mocks::MatrixMockServer},
    };

    #[test]
    fn test_a_second_try_that_says_more_is_the_same_message() {
        let first = serde_json::json!({ "msgtype": "m.text", "body": "hi" });
        let mut second = first.clone();
        second["io.github.orion2809.late"] = true.into();
        assert!(says_the_same(&first, &second));
        assert!(says_the_same(&second, &first));
        second["body"] = "no".into();
        assert!(!says_the_same(&first, &second));
    }

    #[tokio::test(start_paused = true)]
    async fn test_an_upload_may_be_slow_but_not_stand_still() {
        let progress = SharedObservable::new(TransmissionProgress::default());
        let slow = {
            let progress = progress.clone();
            async move {
                for _ in 0..30 {
                    tokio::time::sleep(Duration::from_secs(100)).await;
                    progress.update(|p| p.current += 1);
                }
                Ok("sent")
            }
        };
        assert_eq!(while_it_moves(progress.clone(), slow).await.unwrap(), "sent");

        let started = tokio::time::Instant::now();
        let dead = std::future::pending::<crate::Result<()>>();
        assert_matches!(
            while_it_moves(progress, dead).await,
            Err(crate::Error::ConcurrentRequestFailed)
        );
        assert_eq!(started.elapsed().as_secs(), 120);
    }

    #[test]
    fn test_canonicalize_dependent_events_created_at() {
        // Test to ensure the created_at field is being serialized and retrieved
        // correctly.
        let txn = TransactionId::new();
        let created_at = MilliSecondsSinceUnixEpoch::now();

        let edit = DependentQueuedRequest {
            own_transaction_id: ChildTransactionId::new(),
            parent_transaction_id: txn.clone(),
            kind: DependentQueuedRequestKind::EditEvent {
                new_content: SerializableEventContent::new(
                    &RoomMessageEventContent::text_plain("edit").into(),
                )
                .unwrap(),
                extra_content: None,
            },
            parent_key: None,
            created_at,
        };

        let res = canonicalize_dependent_requests(&[edit]);

        assert_eq!(res.len(), 1);
        assert_let!(DependentQueuedRequestKind::EditEvent { new_content, .. } = &res[0].kind);
        assert_let!(
            AnyMessageLikeEventContent::RoomMessage(msg) = new_content.deserialize().unwrap()
        );
        assert_eq!(msg.body(), "edit");
        assert_eq!(res[0].parent_transaction_id, txn);
        assert_eq!(res[0].created_at, created_at);
    }

    #[test]
    fn test_a_guard_that_could_not_ask_is_asked_again() {
        let said = |msg: &str| {
            let error = QueueWedgeError::GenericApiError { msg: msg.to_owned() };
            crate::Error::SendQueueWedgeError(Box::new(error))
        };
        assert!(is_recoverable(&said(TRY_AGAIN)));
        // Someone has to look at this one.
        assert!(!is_recoverable(&said("identity_changed")));
    }

    #[test]
    fn test_a_page_in_place_of_an_answer_is_tried_again() {
        let answered = |body: &str| {
            let error = serde_json::from_str::<OneField>(body).unwrap_err();
            let error = FromHttpResponseError::Deserialization(DeserializationError::Json(error));
            crate::Error::Http(Box::new(crate::HttpError::Api(Box::new(error))))
        };
        #[derive(Debug, serde::Deserialize)]
        struct OneField {
            #[allow(dead_code)]
            event_id: String,
        }
        assert!(is_recoverable(&answered("<!doctype html><title>Welcome</title>")));
        assert!(is_recoverable(&answered("")));
        // That's the server, and it says the same the next time.
        assert!(!is_recoverable(&answered("{}")));
    }

    #[async_test]
    async fn test_client_no_cycle_with_send_queue() {
        for enabled in [true, false] {
            let client = MockClientBuilder::new(None).build().await;
            let weak_client = client.downgrade();

            {
                let mut sync_response_builder = SyncResponseBuilder::new();

                let room_id = TestRoom::Default;

                // Make sure the client knows about the room.
                client
                    .base_client()
                    .receive_sync_response(
                        sync_response_builder
                            .add_joined_room(JoinedRoomBuilder::new(room_id))
                            .build_sync_response(),
                    )
                    .await
                    .unwrap();

                let room = client.get_room(room_id.into()).unwrap();
                let q = room.send_queue();

                let _watcher = q.subscribe().await;

                client.send_queue().set_enabled(enabled).await;
            }

            drop(client);

            // Give a bit of time for background tasks to die.
            tokio::time::sleep(Duration::from_millis(500)).await;

            // The weak client must be the last reference to the client now.
            let client = weak_client.get();
            assert!(
                client.is_none(),
                "too many strong references to the client: {}",
                Arc::strong_count(&client.unwrap().inner)
            );
        }
    }

    #[test]
    fn test_canonicalize_dependent_events_smoke_test() {
        // Smoke test: canonicalizing a single dependent event returns it.
        let txn = TransactionId::new();

        let edit = DependentQueuedRequest {
            own_transaction_id: ChildTransactionId::new(),
            parent_transaction_id: txn.clone(),
            kind: DependentQueuedRequestKind::EditEvent {
                new_content: SerializableEventContent::new(
                    &RoomMessageEventContent::text_plain("edit").into(),
                )
                .unwrap(),
                extra_content: None,
            },
            parent_key: None,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };
        let res = canonicalize_dependent_requests(&[edit]);

        assert_eq!(res.len(), 1);
        assert_matches!(&res[0].kind, DependentQueuedRequestKind::EditEvent { .. });
        assert_eq!(res[0].parent_transaction_id, txn);
        assert!(res[0].parent_key.is_none());
    }

    #[test]
    fn test_canonicalize_dependent_events_redaction_preferred() {
        // A redaction is preferred over any other kind of dependent event.
        let txn = TransactionId::new();

        let mut inputs = Vec::with_capacity(100);
        let redact = DependentQueuedRequest {
            own_transaction_id: ChildTransactionId::new(),
            parent_transaction_id: txn.clone(),
            kind: DependentQueuedRequestKind::RedactEventWithReason { reason: None },
            parent_key: None,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };

        let edit = DependentQueuedRequest {
            own_transaction_id: ChildTransactionId::new(),
            parent_transaction_id: txn.clone(),
            kind: DependentQueuedRequestKind::EditEvent {
                new_content: SerializableEventContent::new(
                    &RoomMessageEventContent::text_plain("edit").into(),
                )
                .unwrap(),
                extra_content: None,
            },
            parent_key: None,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };

        inputs.push({
            let mut edit = edit.clone();
            edit.own_transaction_id = ChildTransactionId::new();
            edit
        });

        inputs.push(redact);

        for _ in 0..98 {
            let mut edit = edit.clone();
            edit.own_transaction_id = ChildTransactionId::new();
            inputs.push(edit);
        }

        let res = canonicalize_dependent_requests(&inputs);

        assert_eq!(res.len(), 1);
        assert_matches!(&res[0].kind, DependentQueuedRequestKind::RedactEventWithReason { .. });
        assert_eq!(res[0].parent_transaction_id, txn);
    }

    #[test]
    fn test_canonicalize_dependent_events_last_edit_preferred() {
        let parent_txn = TransactionId::new();

        // The latest edit of a list is always preferred.
        let inputs = (0..10)
            .map(|i| DependentQueuedRequest {
                own_transaction_id: ChildTransactionId::new(),
                parent_transaction_id: parent_txn.clone(),
                kind: DependentQueuedRequestKind::EditEvent {
                    new_content: SerializableEventContent::new(
                        &RoomMessageEventContent::text_plain(format!("edit{i}")).into(),
                    )
                    .unwrap(),
                    extra_content: None,
                },
                parent_key: None,
                created_at: MilliSecondsSinceUnixEpoch::now(),
            })
            .collect::<Vec<_>>();

        let txn = inputs[9].parent_transaction_id.clone();

        let res = canonicalize_dependent_requests(&inputs);

        assert_eq!(res.len(), 1);
        assert_let!(DependentQueuedRequestKind::EditEvent { new_content, .. } = &res[0].kind);
        assert_let!(
            AnyMessageLikeEventContent::RoomMessage(msg) = new_content.deserialize().unwrap()
        );
        assert_eq!(msg.body(), "edit9");
        assert_eq!(res[0].parent_transaction_id, txn);
    }

    #[test]
    fn test_canonicalize_multiple_local_echoes() {
        let txn1 = TransactionId::new();
        let txn2 = TransactionId::new();

        let child1 = ChildTransactionId::new();
        let child2 = ChildTransactionId::new();

        let inputs = vec![
            // This one pertains to txn1.
            DependentQueuedRequest {
                own_transaction_id: child1.clone(),
                kind: DependentQueuedRequestKind::RedactEventWithReason { reason: None },
                parent_transaction_id: txn1.clone(),
                parent_key: None,
                created_at: MilliSecondsSinceUnixEpoch::now(),
            },
            // This one pertains to txn2.
            DependentQueuedRequest {
                own_transaction_id: child2,
                kind: DependentQueuedRequestKind::EditEvent {
                    new_content: SerializableEventContent::new(
                        &RoomMessageEventContent::text_plain("edit").into(),
                    )
                    .unwrap(),
                    extra_content: None,
                },
                parent_transaction_id: txn2.clone(),
                parent_key: None,
                created_at: MilliSecondsSinceUnixEpoch::now(),
            },
        ];

        let res = canonicalize_dependent_requests(&inputs);

        // The canonicalization shouldn't depend per event id.
        assert_eq!(res.len(), 2);

        for dependent in res {
            if dependent.own_transaction_id == child1 {
                assert_eq!(dependent.parent_transaction_id, txn1);
                assert_matches!(
                    dependent.kind,
                    DependentQueuedRequestKind::RedactEventWithReason { .. }
                );
            } else {
                assert_eq!(dependent.parent_transaction_id, txn2);
                assert_matches!(dependent.kind, DependentQueuedRequestKind::EditEvent { .. });
            }
        }
    }

    #[test]
    fn test_canonicalize_reactions_after_edits() {
        // Sending reactions should happen after edits to a given event.
        let txn = TransactionId::new();

        let react_id = ChildTransactionId::new();
        let react = DependentQueuedRequest {
            own_transaction_id: react_id.clone(),
            kind: DependentQueuedRequestKind::ReactEvent { key: "🧠".to_owned() },
            parent_transaction_id: txn.clone(),
            parent_key: None,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };

        let edit_id = ChildTransactionId::new();
        let edit = DependentQueuedRequest {
            own_transaction_id: edit_id.clone(),
            kind: DependentQueuedRequestKind::EditEvent {
                new_content: SerializableEventContent::new(
                    &RoomMessageEventContent::text_plain("edit").into(),
                )
                .unwrap(),
                extra_content: None,
            },
            parent_transaction_id: txn,
            parent_key: None,
            created_at: MilliSecondsSinceUnixEpoch::now(),
        };

        let res = canonicalize_dependent_requests(&[react, edit]);

        assert_eq!(res.len(), 2);
        assert_eq!(res[0].own_transaction_id, edit_id);
        assert_eq!(res[1].own_transaction_id, react_id);
    }

    /// While one lane sends a message, somebody cancels it, and the other lane
    /// is done with a file. The message can get through: then it's redacted.
    #[async_test]
    async fn test_what_is_being_sent_is_taken_back_only_once_its_known_whether_it_was_sent() {
        let mock = MatrixMockServer::new().await;
        let client = mock.client_builder().build().await;
        let room = mock.sync_default_joined_room(&client).await;
        mock.mock_room_state_encryption().plain().mount().await;
        client.send_queue().set_enabled(false).await;

        let q = room.send_queue();
        q.send(RoomMessageEventContent::text_plain("hello").into()).await.unwrap();
        let queue = &q.inner.queue;
        let store = client.state_store();
        let next = queue.peek_next_to_send(Lane::Rest).await.unwrap();
        let Next::Send(request, _) = next else { panic!("nothing to send") };
        let id = request.transaction_id;
        assert!(queue.cancel_event(&id, None).await.unwrap());

        // The lane of the files.
        queue.apply_dependent_requests(&mut Vec::new()).await.unwrap();
        let waits = store.load_dependent_queued_requests(room.room_id()).await.unwrap();
        assert_eq!(waits.len(), 1);

        let sent = SentRequestKey::Event {
            event_id: event_id!("$sent").to_owned(),
            event: Raw::new(&RoomMessageEventContent::text_plain("hello").into()).unwrap(),
            event_type: "m.room.message".to_owned(),
        };
        queue.mark_as_sent(&id, sent).await.unwrap();
        let waits = store.load_dependent_queued_requests(room.room_id()).await.unwrap();
        assert!(waits[0].parent_key.is_some());
        assert!(store.load_send_queue_requests(room.room_id()).await.unwrap().is_empty());
    }

    /// Somebody corrects a message that the server may have, and it's refused
    /// before they're done. Nothing would send it, and it says "Sending".
    #[cfg(feature = "post-quantum")]
    #[async_test]
    async fn test_a_refused_message_is_looked_at_again_once_its_corrected() {
        let mock = MatrixMockServer::new().await;
        let client = mock.client_builder().build().await;
        let room = mock.sync_default_joined_room(&client).await;
        client.send_queue().set_enabled(false).await;

        let q = room.send_queue();
        q.send(RoomMessageEventContent::text_plain("hello").into()).await.unwrap();
        let (queue, store) = (&q.inner.queue, client.state_store());
        let Next::Send(request, _) = queue.peek_next_to_send(Lane::Rest).await.unwrap() else {
            panic!("nothing to send")
        };
        // Until it's sent off, the server certainly doesn't have it.
        let id = request.transaction_id;
        assert!(!queue.may_be_on_server(store, &id).await.unwrap());
        assert!(client.send_queue().note_try(&id).await.is_some());
        let reason = QueueWedgeError::GenericApiError { msg: "refused".to_owned() };
        queue.mark_as_wedged(&id, reason).await.unwrap();

        let words = RoomMessageEventContent::text_plain("hi").into();
        let words = SerializableEventContent::new(&words).unwrap();
        assert!(queue.replace_event(&id, words).await.unwrap().is_some());
        let waits = store.load_send_queue_requests(room.room_id()).await.unwrap();
        assert!(waits[0].error.is_none());
        // Its first words go first.
        assert_eq!(store.load_dependent_queued_requests(room.room_id()).await.unwrap().len(), 1);
    }

    #[async_test]
    async fn test_request_wedged_by_a_rejected_token_is_unwedged_on_lag() {
        let mock = MatrixMockServer::new().await;
        let client = mock.client_builder().build().await;
        let room = mock.sync_default_joined_room(&client).await;

        let q = room.send_queue();
        let (_, mut watch) = q.subscribe().await.unwrap();

        mock.mock_room_state_encryption().plain().mount().await;
        mock.mock_room_send().error_unknown_token(false).mock_once().mount().await;
        mock.mock_room_send().ok(event_id!("$42")).mock_once().mount().await;

        q.send(RoomMessageEventContent::text_plain("hello").into()).await.unwrap();

        assert_let!(Ok(RoomSendQueueUpdate::NewLocalEvent(_)) = watch.recv().await);
        assert_let!(
            Ok(RoomSendQueueUpdate::SendError { is_recoverable: false, .. }) = watch.recv().await
        );

        // The token gets refreshed, then rejected again before the send queue
        // gets to see the refresh, so all it sees is a lag.
        let sender = &client.auth_ctx().session_change_sender;
        sender.send(SessionChange::TokensRefreshed).unwrap();
        sender.send(SessionChange::UnknownToken(UnknownTokenErrorData::new())).unwrap();

        // Which is still enough for the request to be retried.
        assert_let!(Ok(RoomSendQueueUpdate::RetryEvent { .. }) = watch.recv().await);
        assert_let!(Ok(RoomSendQueueUpdate::SentEvent { .. }) = watch.recv().await);
    }

    #[test]
    fn test_build_timeline_event() {
        let content = serde_json::value::to_raw_value(&serde_json::json!({
            "msgtype": "m.text",
            "body": "some text",
        }))
        .unwrap();

        let now = UInt::new(1_700_000_000_000).unwrap();

        let event = build_timeline_event(
            event_id!("$123"),
            now,
            User::Bob.into(),
            "m.room.message",
            content,
        );

        assert_eq!(event["event_id"], "$123");
        assert_eq!(event["origin_server_ts"].as_u64(), Some(now.into()));
        assert_eq!(event["sender"], User::Bob);
        assert_eq!(event["type"], "m.room.message");
        assert_eq!(event["content"]["msgtype"], "m.text");
        assert_eq!(event["content"]["body"], "some text");
    }

    #[test]
    fn test_build_redaction_event_no_content_field_redacts() {
        let now = UInt::new(1_700_000_000_000).unwrap();

        let event = build_redaction_event(
            event_id!("$123"),
            now,
            User::Alice.into(),
            event_id!("$1234"),
            Some("reason"),
            false,
        );

        assert_eq!(event["event_id"], "$123");
        assert_eq!(event["origin_server_ts"].as_u64(), Some(now.into()));
        assert_eq!(event["sender"], User::Alice);
        assert_eq!(event["type"], "m.room.redaction");
        assert_eq!(event["redacts"], "$1234");
        assert_eq!(event["content"]["reason"], "reason");
    }

    #[test]
    fn test_build_redaction_event_content_field_redacts() {
        let now = UInt::new(1_700_000_000_000).unwrap();

        let event = build_redaction_event(
            event_id!("$123"),
            now,
            User::Alice.into(),
            event_id!("$1234"),
            Some("reason"),
            true,
        );

        assert_eq!(event["event_id"], "$123");
        assert_eq!(event["origin_server_ts"].as_u64(), Some(now.into()));
        assert_eq!(event["sender"], User::Alice);
        assert_eq!(event["type"], "m.room.redaction");
        assert_eq!(event["content"]["redacts"], "$1234");
        assert_eq!(event["content"]["reason"], "reason");
    }
}
