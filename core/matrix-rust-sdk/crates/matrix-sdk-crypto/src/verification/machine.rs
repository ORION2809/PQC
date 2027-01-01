// Copyright 2020 The Matrix.org Foundation C.I.C.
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
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use matrix_sdk_common::locks::RwLock as StdRwLock;
use ruma::{
    DeviceId, EventId, MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedUserId, RoomId,
    TransactionId, UInt, UserId,
    events::{
        AnyToDeviceEvent, AnyToDeviceEventContent, ToDeviceEvent,
        key::verification::{
            VerificationMethod, request::ToDeviceKeyVerificationRequestEventContent,
        },
    },
    serde::Raw,
    uint,
};
use tokio::sync::Mutex;
use tracing::{Span, debug, info, instrument, trace, warn};

use super::{
    FlowId, Verification, VerificationResult, VerificationStore,
    cache::{RequestInfo, VerificationCache},
    event_enums::{AnyEvent, AnyVerificationContent, OutgoingContent, RequestContent},
    requests::VerificationRequest,
    sas::Sas,
};
#[cfg(feature = "post-quantum")]
use super::{MissingKeys, compared_keys::ShownKey};
use crate::{
    DeviceData, OtherUserIdentityData,
    olm::{PrivateCrossSigningIdentity, StaticAccountData},
    store::{CryptoStoreError, CryptoStoreWrapper},
    types::requests::{
        OutgoingRequest, OutgoingVerificationRequest, RoomMessageRequest, ToDeviceRequest,
    },
};

/// Milliseconds that the server's clock is ahead of this device's.
static SERVER_AHEAD: AtomicI64 = AtomicI64::new(0);

/// Tell how far the server's clock is ahead of this device's.
///
/// The device that asks for a verification and the one that is asked can both
/// have a wrong clock. If they agree on the server's, a request doesn't look
/// too old for that.
pub fn set_server_ahead(milliseconds: i64) {
    SERVER_AHEAD.store(milliseconds, Ordering::Relaxed);
}

/// No time zone explains more than that.
const TOO_FAR: u64 = 26 * 60 * 60 * 1000;

/// Now, by whichever clock is ahead: this one may be weeks behind until somebody
/// sets it.
pub(crate) fn latest_now() -> MilliSecondsSinceUnixEpoch {
    let now = MilliSecondsSinceUnixEpoch::now();
    let ahead = SERVER_AHEAD.load(Ordering::Relaxed).max(0);
    UInt::new(u64::from(now.get()).saturating_add_signed(ahead))
        .map_or(now, MilliSecondsSinceUnixEpoch)
}

/// Whether the server's clock says about the same as ours.
pub(crate) fn is_clock_right() -> bool {
    SERVER_AHEAD.load(Ordering::Relaxed).unsigned_abs() <= TOO_FAR
}

/// The time at the server, as far as we know. A difference that no time zone
/// explains isn't believed.
pub(super) fn server_now() -> MilliSecondsSinceUnixEpoch {
    let now = MilliSecondsSinceUnixEpoch::now();
    let ahead = SERVER_AHEAD.load(Ordering::Relaxed);
    if ahead.unsigned_abs() > TOO_FAR {
        return now;
    }
    UInt::new(u64::from(now.get()).saturating_add_signed(ahead))
        .map_or(now, MilliSecondsSinceUnixEpoch)
}

/// A request from a device that isn't known yet.
#[derive(Debug)]
struct EarlyRequest {
    sender: OwnedUserId,
    flow_id: FlowId,
    content: ToDeviceKeyVerificationRequestEventContent,
    #[cfg(feature = "post-quantum")]
    shown_key: Option<ShownKey>,
}

/// So many of them are kept. Anyone can send one.
const MOST_EARLY_REQUESTS: usize = 10;
/// Each of them can come from any user.
const MOST_EARLY_REQUESTS_OF_ONE: usize = 2;

/// The oldest go first, but nobody else pushes out those of our own devices.
fn make_room_for(early: &mut Vec<EarlyRequest>, sender: &UserId, own: &UserId) {
    let is_theirs = |one: &EarlyRequest| one.sender == sender;
    while sender != own
        && early.iter().filter(|one| is_theirs(one)).count() >= MOST_EARLY_REQUESTS_OF_ONE
        && let Some(oldest) = early.iter().position(is_theirs)
    {
        early.remove(oldest);
    }
    while early.len() >= MOST_EARLY_REQUESTS {
        let oldest = early.iter().position(|one| one.sender != own || sender == own);
        early.remove(oldest.unwrap_or(0));
    }
}

#[derive(Clone, Debug)]
pub struct VerificationMachine {
    pub(crate) store: VerificationStore,
    verifications: VerificationCache,
    requests: Arc<StdRwLock<HashMap<OwnedUserId, HashMap<String, VerificationRequest>>>>,
    early_requests: Arc<StdRwLock<Vec<EarlyRequest>>>,
    /// The ML-DSA key in the message that is handled now.
    #[cfg(feature = "post-quantum")]
    shown_key: Arc<StdRwLock<Option<ShownKey>>>,
}

impl VerificationMachine {
    pub(crate) fn new(
        account: StaticAccountData,
        identity: Arc<Mutex<PrivateCrossSigningIdentity>>,
        store: Arc<CryptoStoreWrapper>,
    ) -> Self {
        Self {
            store: VerificationStore { account, private_identity: identity, inner: store },
            verifications: VerificationCache::new(),
            requests: Default::default(),
            early_requests: Default::default(),
            #[cfg(feature = "post-quantum")]
            shown_key: Default::default(),
        }
    }

    /// A message for this device came. If it's one from a new device of ours
    /// that shows its ML-DSA key, remember that for when the message is handled.
    #[cfg(feature = "post-quantum")]
    pub(crate) fn look_for_key(&self, event: &Raw<AnyToDeviceEvent>) {
        let key = ShownKey::in_event(event).filter(|key| key.sender == self.own_user_id());
        *self.shown_key.write() = key;
    }

    /// Add the key that came with the message to a new device of ours. Only the
    /// comparison that follows gets to see it.
    #[cfg(feature = "post-quantum")]
    async fn with_shown_key(
        &self,
        device: DeviceData,
        flow_id: &FlowId,
        shown: Option<ShownKey>,
    ) -> Result<DeviceData, CryptoStoreError> {
        let shown = shown.filter(|key| key.is_from(&device, flow_id.as_str()));

        let Some(shown) = shown else { return Ok(device) };
        let ours = self.store.get_user_identity(self.own_user_id()).await?;
        let Some(ours) = ours.and_then(|identity| identity.into_own()) else {
            return Ok(device);
        };

        // What a certificate says counts more. But one for an identity that we had before says
        // nothing about this one. The device has to be approved again then, and its key is still
        // the one in there.
        if device.hybrid().is_some_and(|known| {
            Some(known.fingerprint) == ours.hybrid().fingerprint().copied()
                || known.ml_dsa_key != *shown.key()
        }) {
            return Ok(device);
        }

        Ok(shown.of_device(device, &ours))
    }

    /// Whether a request waits until the device that sent it is known.
    pub(crate) fn has_early_request(&self, sender: &UserId, flow_id: &str) -> bool {
        let early = self.early_requests.read();
        early.iter().any(|one| one.sender == sender && one.flow_id.as_str() == flow_id)
    }

    /// The keys of the sender were queried. If its request still waits and is
    /// still fresh, it's one like any other now.
    pub(crate) async fn take_up_early_request(
        &self,
        sender: &UserId,
        flow_id: &str,
    ) -> Result<(), CryptoStoreError> {
        let known = |one: &EarlyRequest| one.sender == sender && one.flow_id.as_str() == flow_id;
        let device_id = {
            let early = self.early_requests.read();
            let Some(one) = early.iter().find(|one| known(one)) else { return Ok(()) };
            one.content.from_device.clone()
        };
        let Some(device_data) = self.store.get_device(sender, &device_id).await? else {
            // It can ask a moment before the server has its keys. So the request waits, as long as it's
            // fresh.
            warn!(?sender, "The device that wants to verify isn't known to the server either");
            return Ok(());
        };

        // It can have been cancelled just now.
        let request = {
            let mut early = self.early_requests.write();
            let Some(place) = early.iter().position(known) else { return Ok(()) };
            early.remove(place)
        };
        if !Self::is_timestamp_valid(request.content.timestamp) {
            return Ok(());
        }
        #[cfg(feature = "post-quantum")]
        let device_data =
            self.with_shown_key(device_data, &request.flow_id, request.shown_key).await?;

        self.insert_request(VerificationRequest::from_request(
            self.verifications.clone(),
            self.store.clone(),
            sender,
            request.flow_id,
            &RequestContent::ToDevice(&request.content),
            device_data,
        ));
        Ok(())
    }

    pub(crate) fn own_user_id(&self) -> &UserId {
        &self.store.account.user_id
    }

    pub(crate) fn own_device_id(&self) -> &DeviceId {
        &self.store.account.device_id
    }

    #[instrument(skip(self), fields(flow_id))]
    pub(crate) fn request_to_device_verification(
        &self,
        user_id: &UserId,
        recipient_devices: Vec<OwnedDeviceId>,
        methods: Option<Vec<VerificationMethod>>,
    ) -> (VerificationRequest, OutgoingVerificationRequest) {
        let flow_id = FlowId::from(TransactionId::new());
        Span::current().record("flow_id", flow_id.as_str());

        info!("Creating new to-device VerificationRequest to track sent to-device message");

        let verification = VerificationRequest::new(
            self.verifications.clone(),
            self.store.clone(),
            flow_id,
            user_id,
            recipient_devices,
            methods,
        );

        self.insert_request(verification.clone());

        let request = verification.request_to_device();

        (verification, request.into())
    }

    #[instrument(skip_all, fields(other_user_id=?identity.user_id(), flow_id, methods))]
    pub fn request_verification(
        &self,
        identity: &OtherUserIdentityData,
        room_id: &RoomId,
        request_event_id: &EventId,
        methods: Option<Vec<VerificationMethod>>,
    ) -> VerificationRequest {
        let flow_id = FlowId::InRoom(room_id.to_owned(), request_event_id.to_owned());
        Span::current().record("flow_id", flow_id.as_str());

        info!("Creating new in-room VerificationRequest to track sent event {request_event_id}");

        let request = VerificationRequest::new(
            self.verifications.clone(),
            self.store.clone(),
            flow_id,
            identity.user_id(),
            vec![],
            methods,
        );

        self.insert_request(request.clone());

        request
    }

    pub async fn start_sas(
        &self,
        device: DeviceData,
    ) -> Result<(Sas, OutgoingVerificationRequest), CryptoStoreError> {
        let identities = self.store.get_identities(device.clone()).await?;
        #[cfg(feature = "post-quantum")]
        if !identities.can_compare() {
            return Err(CryptoStoreError::backend(MissingKeys));
        }
        let (sas, content) = Sas::start(identities, TransactionId::new(), true, None, None);

        let request = match content {
            OutgoingContent::Room(r, c) => {
                RoomMessageRequest { room_id: r, txn_id: TransactionId::new(), content: c }.into()
            }
            OutgoingContent::ToDevice(c) => {
                let request = ToDeviceRequest::with_id(
                    device.user_id(),
                    device.device_id().to_owned(),
                    &c,
                    TransactionId::new(),
                );

                self.verifications.insert_sas(sas.clone());

                request.into()
            }
        };

        Ok((sas, request))
    }

    pub fn get_request(
        &self,
        user_id: &UserId,
        flow_id: impl AsRef<str>,
    ) -> Option<VerificationRequest> {
        self.requests.read().get(user_id)?.get(flow_id.as_ref()).cloned()
    }

    pub fn get_requests(&self, user_id: &UserId) -> Vec<VerificationRequest> {
        self.requests.read().get(user_id).map(|v| v.values().cloned().collect()).unwrap_or_default()
    }

    /// Add a new `VerificationRequest` object to the cache. If there are any
    /// existing requests with this user (and different flow_id), both the
    /// existing and new request will be cancelled.
    fn insert_request(&self, request: VerificationRequest) {
        if let Some(r) = self.get_request(request.other_user(), request.flow_id().as_str()) {
            debug!(flow_id = r.flow_id().as_str(), "Ignoring known verification request",);
            return;
        }

        let mut requests = self.requests.write();
        let user_requests = requests.entry(request.other_user().to_owned()).or_default();

        // Cancel all the old verifications requests as well as the new one we
        // have for this user if someone tries to have two verifications going
        // on at once.
        for old_verification in user_requests.values_mut() {
            // Not part of the upstream SDK: whoever asks once more was closed in between, and
            // knows nothing of the first question, or asks from another device now. Only the
            // newer one counts.
            let asks_again = !old_verification.we_started() && !request.we_started();
            if asks_again {
                let is_unanswered = old_verification.is_unanswered();
                if !old_verification.is_cancelled()
                    && !old_verification.is_done()
                    && let Some(r) = old_verification.cancel()
                    && !is_unanswered
                {
                    self.verifications.add_request(r.into())
                }
                continue;
            }

            // Not part of the upstream SDK: both people asked at the same moment, and nobody has said
            // yes yet. Each side has the same two questions, so both keep the one with the smaller name.
            if old_verification.we_started() != request.we_started()
                && old_verification.was_only_just_asked()
                && request.was_only_just_asked()
            {
                let old_stays = old_verification.flow_id().as_str() < request.flow_id().as_str();
                let goes = if old_stays { &request } else { &*old_verification };

                let is_unanswered = goes.is_unanswered();
                if let Some(r) = goes.cancel()
                    && !is_unanswered
                {
                    self.verifications.add_request(r.into())
                }
                continue;
            }

            // Not part of the upstream SDK: they ask, and nobody has answered our question from some
            // time ago. It never reached them, or their app was closed since and knows nothing of it.
            // Theirs is the one that both know.
            if old_verification.waits_for_an_answer() && !request.we_started() {
                if let Some(r) = old_verification.cancel() {
                    self.verifications.add_request(r.into())
                }
                continue;
            }

            if !old_verification.is_cancelled() {
                warn!(
                    user_id = ?request.other_user(),
                    old_flow_id = old_verification.flow_id().as_str(),
                    new_flow_id = request.flow_id().as_str(),
                    "Received a new verification request whilst another request \
                    with the same user is ongoing. Cancelling both requests."
                );

                for goes in [&*old_verification, &request] {
                    let is_unanswered = goes.is_unanswered();
                    if let Some(r) = goes.cancel()
                        && !is_unanswered
                    {
                        self.verifications.add_request(r.into())
                    }
                }
            }
        }

        // We still want to add the new verification request, in case users want
        // to inspect the verification object a matching
        // `m.key.verification.request` produced.
        user_requests.insert(request.flow_id().as_str().to_owned(), request);
    }

    pub fn get_verification(&self, user_id: &UserId, flow_id: &str) -> Option<Verification> {
        self.verifications.get(user_id, flow_id)
    }

    pub fn get_sas(&self, user_id: &UserId, flow_id: &str) -> Option<Box<Sas>> {
        self.verifications.get_sas(user_id, flow_id)
    }

    fn is_timestamp_valid(timestamp: MilliSecondsSinceUnixEpoch) -> bool {
        // The event should be ignored if the event is older than 10 minutes
        let old_timestamp_threshold: UInt = uint!(600);
        // The event should be ignored if the event is 5 minutes or more into
        // the future.
        let timestamp_threshold: UInt = uint!(300);

        let timestamp = timestamp.as_secs();
        let now = server_now().as_secs();

        !(now.saturating_sub(timestamp) > old_timestamp_threshold
            || timestamp.saturating_sub(now) > timestamp_threshold)
    }

    fn queue_up_content(
        &self,
        recipient: &UserId,
        recipient_device: &DeviceId,
        content: OutgoingContent,
        request_id: Option<RequestInfo>,
    ) {
        self.verifications.queue_up_content(recipient, recipient_device, content, request_id)
    }

    pub fn mark_request_as_sent(&self, request_id: &TransactionId) {
        self.verifications.mark_request_as_sent(request_id);
    }

    pub fn outgoing_messages(&self) -> Vec<OutgoingRequest> {
        self.verifications.outgoing_requests()
    }

    pub fn garbage_collect(&self) -> Vec<Raw<AnyToDeviceEvent>> {
        let mut events = vec![];

        let mut requests: Vec<OutgoingVerificationRequest> = {
            let mut requests = self.requests.write();

            for user_verification in requests.values_mut() {
                user_verification.retain(|_, v| !(v.is_done() || v.is_cancelled()));
            }
            requests.retain(|_, v| !v.is_empty());

            requests.values().flatten().filter_map(|(_, v)| v.cancel_if_timed_out()).collect()
        };

        requests.extend(self.verifications.garbage_collect());

        for request in requests {
            if let Ok(OutgoingContent::ToDevice(to_device)) = request.clone().try_into()
                && let AnyToDeviceEventContent::KeyVerificationCancel(content) = *to_device
            {
                let event = ToDeviceEvent::new(self.own_user_id().to_owned(), content);

                events.push(
                    Raw::new(&event)
                        .expect("Failed to serialize m.key_verification.cancel event")
                        .cast(),
                );
            }

            self.verifications.add_verification_request(request)
        }

        events
    }

    async fn mark_sas_as_done(
        &self,
        sas: &Sas,
        out_content: Option<OutgoingContent>,
    ) -> Result<(), CryptoStoreError> {
        match sas.mark_as_done().await? {
            VerificationResult::Ok => {
                if let Some(c) = out_content {
                    self.queue_up_content(sas.other_user_id(), sas.other_device_id(), c, None);
                }
            }
            VerificationResult::Cancel(c) => {
                if let Some(r) = sas.cancel_with_code(c) {
                    self.verifications.add_request(r.into());
                }
            }
            VerificationResult::SignatureUpload(r) => {
                self.verifications.add_request(r.into());

                if let Some(c) = out_content {
                    self.queue_up_content(sas.other_user_id(), sas.other_device_id(), c, None);
                }
            }
        }

        Ok(())
    }

    #[instrument(skip_all, fields(flow_id))]
    pub async fn receive_any_event(
        &self,
        event: impl Into<AnyEvent<'_>>,
    ) -> Result<(), CryptoStoreError> {
        let event = event.into();

        let Ok(flow_id) = FlowId::try_from(&event) else {
            // This isn't a verification event, return early.
            return Ok(());
        };
        Span::current().record("flow_id", flow_id.as_str());

        let flow_id_mismatch = || {
            warn!(
                flow_id = flow_id.as_str(),
                "Received a verification event with a mismatched flow id, \
                 the verification object was created for a in-room \
                 verification but an event was received over to-device \
                 messaging or vice versa"
            );
        };

        let event_sent_from_us = |event: &AnyEvent<'_>, from_device: &DeviceId| {
            if event.sender() == self.store.account.user_id {
                from_device == self.store.account.device_id || event.is_room_event()
            } else {
                false
            }
        };

        let Some(content) = event.verification_content() else { return Ok(()) };
        match &content {
            AnyVerificationContent::Request(r) => {
                info!(
                    sender = ?event.sender(),
                    from_device = r.from_device().as_str(),
                    "Received a new verification request",
                );

                let Some(timestamp) = event.timestamp() else {
                    warn!(
                        from_device = r.from_device().as_str(),
                        "The key verification request didn't contain a valid timestamp"
                    );
                    return Ok(());
                };

                if !Self::is_timestamp_valid(timestamp) {
                    info!(
                        from_device = r.from_device().as_str(),
                        ?timestamp,
                        "The received verification request was too old or too far into the future",
                    );
                    return Ok(());
                }

                if event_sent_from_us(&event, r.from_device()) {
                    trace!(
                        from_device = r.from_device().as_str(),
                        "The received verification request was sent by us, ignoring it",
                    );
                    return Ok(());
                }

                // In-room requests are visible to every room member, but only
                // the user named in `to` should act on them.
                if let Some(to) = r.to()
                    && to != self.store.account.user_id
                {
                    trace!(
                        from_device = r.from_device().as_str(),
                        ?to,
                        "The received verification request isn't intended for us, ignoring it",
                    );
                    return Ok(());
                }

                #[cfg(feature = "post-quantum")]
                let shown_key = self.shown_key.write().take();
                let Some(device_data) =
                    self.store.get_device(event.sender(), r.from_device()).await?
                else {
                    warn!("The device that sent this verification request isn't known yet");
                    if let RequestContent::ToDevice(content) = r {
                        let mut early = self.early_requests.write();
                        early.retain(|one| Self::is_timestamp_valid(one.content.timestamp));
                        make_room_for(&mut early, event.sender(), self.own_user_id());
                        early.push(EarlyRequest {
                            sender: event.sender().to_owned(),
                            flow_id,
                            content: (*content).clone(),
                            #[cfg(feature = "post-quantum")]
                            shown_key,
                        });
                    }
                    return Ok(());
                };
                #[cfg(feature = "post-quantum")]
                let device_data = self.with_shown_key(device_data, &flow_id, shown_key).await?;

                let request = VerificationRequest::from_request(
                    self.verifications.clone(),
                    self.store.clone(),
                    event.sender(),
                    flow_id,
                    r,
                    device_data,
                );

                self.insert_request(request);
            }
            AnyVerificationContent::Cancel(c) => {
                self.early_requests.write().retain(|one| {
                    one.sender != event.sender() || one.flow_id.as_str() != flow_id.as_str()
                });
                if let Some(verification) = self.get_request(event.sender(), flow_id.as_str()) {
                    verification.receive_cancel(event.sender(), c);
                }

                if let Some(verification) = self.get_verification(event.sender(), flow_id.as_str())
                {
                    match verification {
                        Verification::SasV1(sas) => {
                            // This won't produce an outgoing content
                            let _ = sas.receive_any_event(event.sender(), &content);
                        }
                        #[cfg(feature = "qrcode")]
                        Verification::QrV1(qr) => qr.receive_cancel(event.sender(), c),
                    }
                }
            }
            AnyVerificationContent::Ready(c) => {
                let Some(request) = self.get_request(event.sender(), flow_id.as_str()) else {
                    return Ok(());
                };

                if request.flow_id() == &flow_id {
                    if let Some(device_data) =
                        self.store.get_device(event.sender(), c.from_device()).await?
                    {
                        #[cfg(feature = "post-quantum")]
                        let shown_key = self.shown_key.write().take();
                        #[cfg(feature = "post-quantum")]
                        let device_data =
                            self.with_shown_key(device_data, &flow_id, shown_key).await?;
                        request.receive_ready(event.sender(), c, device_data);
                    } else {
                        warn!("Could not retrieve the data for the accepting device, ignoring it");
                    }
                } else {
                    flow_id_mismatch();
                }
            }
            AnyVerificationContent::Start(c) => {
                if let Some(request) = self.get_request(event.sender(), flow_id.as_str()) {
                    if request.flow_id() == &flow_id {
                        Box::pin(request.receive_start(event.sender(), c)).await?
                    } else {
                        flow_id_mismatch();
                    }
                } else if cfg!(feature = "post-quantum") {
                    // This app always asks first. An answer to this would show anybody whether
                    // this device is connected right now.
                    trace!("A comparison that nobody asked for, ignoring it");
                } else if let FlowId::ToDevice(_) = flow_id {
                    // TODO remove this soon, this has been deprecated by
                    // MSC3122
                    // https://github.com/matrix-org/matrix-doc/pull/3122
                    if let Some(device) =
                        self.store.get_device(event.sender(), c.from_device()).await?
                    {
                        let identities = self.store.get_identities(device).await?;

                        match Sas::from_start_event(flow_id, c, identities, None, false) {
                            Ok(sas) => {
                                self.verifications.insert_sas(sas);
                            }
                            Err(cancellation) => self.queue_up_content(
                                event.sender(),
                                c.from_device(),
                                cancellation,
                                None,
                            ),
                        }
                    }
                }
            }
            AnyVerificationContent::Accept(_) | AnyVerificationContent::Key(_) => {
                let Some(sas) = self.get_sas(event.sender(), flow_id.as_str()) else {
                    return Ok(());
                };

                if sas.flow_id() != &flow_id {
                    flow_id_mismatch();
                    return Ok(());
                }

                let Some((content, request_info)) = sas.receive_any_event(event.sender(), &content)
                else {
                    return Ok(());
                };

                self.queue_up_content(
                    sas.other_user_id(),
                    sas.other_device_id(),
                    content,
                    request_info,
                );
            }
            AnyVerificationContent::Mac(_) => {
                let Some(s) = self.get_sas(event.sender(), flow_id.as_str()) else { return Ok(()) };

                if s.flow_id() != &flow_id {
                    flow_id_mismatch();
                    return Ok(());
                }

                let content = s.receive_any_event(event.sender(), &content);

                if s.is_done() {
                    Box::pin(self.mark_sas_as_done(&s, content.map(|(c, _)| c))).await?;
                } else {
                    // Even if we are not done (yet), there might be content to
                    // send out, e.g. in the case where we are done with our
                    // side of the verification process, but the other side has
                    // not yet sent their "done".
                    let Some((content, request_id)) = content else { return Ok(()) };

                    self.queue_up_content(
                        s.other_user_id(),
                        s.other_device_id(),
                        content,
                        request_id,
                    );
                }
            }
            AnyVerificationContent::Done(c) => {
                if let Some(verification) = self.get_request(event.sender(), flow_id.as_str()) {
                    verification.receive_done(event.sender(), c);
                }

                #[allow(clippy::single_match)]
                match self.get_verification(event.sender(), flow_id.as_str()) {
                    Some(Verification::SasV1(sas)) => {
                        let content = sas.receive_any_event(event.sender(), &content);

                        if sas.is_done() {
                            Box::pin(self.mark_sas_as_done(&sas, content.map(|(c, _)| c))).await?;
                        }
                    }
                    #[cfg(feature = "qrcode")]
                    Some(Verification::QrV1(qr)) => {
                        let (cancellation, request) = Box::pin(qr.receive_done(c)).await?;

                        if let Some(c) = cancellation {
                            self.verifications.add_request(c.into())
                        }

                        if let Some(s) = request {
                            self.verifications.add_request(s.into())
                        }
                    }
                    None => {}
                }
            }
        }

        Ok(())
    }

    /**
     * Utility function to build the public identity (i.e., an
     * [`OwnUserIdentityData`]) corresponding to the private identity
     * stored in the `VerificationStore`.
     */
    #[cfg(test)]
    pub async fn get_own_user_identity_data(
        &self,
    ) -> Result<crate::OwnUserIdentityData, crate::SignatureError> {
        self.store.private_identity.lock().await.to_public_identity().await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use matrix_sdk_test::{async_test, event_factory::EventFactory};
    use ruma::{
        MilliSecondsSinceUnixEpoch, TransactionId, UserId, event_id,
        events::{
            AnyMessageLikeEvent, AnyToDeviceEvent,
            room::message::{MessageType, RoomMessageEventContent},
        },
        room_id, user_id,
    };
    use tokio::sync::Mutex;

    use super::{Sas, VerificationMachine};
    use crate::{
        Account, VerificationRequest,
        olm::PrivateCrossSigningIdentity,
        store::{CryptoStoreWrapper, MemoryStore},
        verification::{
            FlowId, VerificationStore,
            cache::VerificationCache,
            event_enums::{AcceptContent, KeyContent, MacContent, OutgoingContent},
            tests::{
                alice_device_id, alice_id, bob_device_id, bob_id, setup_stores,
                wrap_any_to_device_content,
            },
        },
    };

    async fn verification_machine() -> (VerificationMachine, VerificationStore) {
        let (_account, store, _bob, bob_store) = setup_stores().await;

        let machine = VerificationMachine {
            store,
            verifications: VerificationCache::new(),
            requests: Default::default(),
            early_requests: Default::default(),
            #[cfg(feature = "post-quantum")]
            shown_key: Default::default(),
        };

        (machine, bob_store)
    }

    async fn setup_verification_machine() -> (VerificationMachine, Sas) {
        let (machine, bob_store) = verification_machine().await;

        let alice_device =
            bob_store.get_device(alice_id(), alice_device_id()).await.unwrap().unwrap();

        let identities = bob_store.get_identities(alice_device).await.unwrap();
        let (bob_sas, start_content) =
            Sas::start(identities, TransactionId::new(), true, None, None);

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_sas.user_id(), start_content))
            .await
            .unwrap();

        (machine, bob_sas)
    }

    #[async_test]
    async fn test_create() {
        let alice = Account::with_device_id(alice_id(), alice_device_id());
        let identity = Arc::new(Mutex::new(PrivateCrossSigningIdentity::empty(alice_id())));
        let _ = VerificationMachine::new(
            alice.static_data,
            identity,
            Arc::new(CryptoStoreWrapper::new(alice_id(), alice_device_id(), MemoryStore::new())),
        );
    }

    #[async_test]
    async fn test_a_request_from_an_unknown_device_waits_for_its_keys() {
        use ruma::{
            events::{
                ToDeviceEvent,
                key::verification::{
                    VerificationMethod,
                    cancel::{CancelCode, ToDeviceKeyVerificationCancelEventContent},
                    request::ToDeviceKeyVerificationRequestEventContent,
                },
            },
            owned_device_id,
        };

        use crate::{store::types::Changes, types::events::ToDeviceEvents};

        let (machine, _) = verification_machine().await;
        let new_device = Account::with_device_id(bob_id(), &owned_device_id!("NEWDEVICE"));
        let ask = |flow: &str| {
            ToDeviceEvents::KeyVerificationRequest(ToDeviceEvent::new(
                bob_id().to_owned(),
                ToDeviceKeyVerificationRequestEventContent::new(
                    new_device.device_id().to_owned(),
                    flow.into(),
                    vec![VerificationMethod::SasV1],
                    MilliSecondsSinceUnixEpoch::now(),
                ),
            ))
        };
        for flow in ["first", "second"] {
            machine.receive_any_event(&ask(flow)).await.unwrap();
            assert!(machine.has_early_request(bob_id(), flow));
            assert!(machine.get_request(bob_id(), flow).is_none());
        }

        // One is cancelled before anything is known.
        let cancel = ToDeviceEvents::KeyVerificationCancel(ToDeviceEvent::new(
            bob_id().to_owned(),
            ToDeviceKeyVerificationCancelEventContent::new(
                "first".into(),
                "changed my mind".to_owned(),
                CancelCode::User,
            ),
        ));
        machine.receive_any_event(&cancel).await.unwrap();

        // Others can't fill the list, and don't push out what our own device asked.
        let from = |user: &str, flow: &str| {
            ToDeviceEvents::KeyVerificationRequest(ToDeviceEvent::new(
                ruma::OwnedUserId::try_from(user).unwrap(),
                ToDeviceKeyVerificationRequestEventContent::new(
                    owned_device_id!("NOBODYS"),
                    flow.into(),
                    vec![VerificationMethod::SasV1],
                    MilliSecondsSinceUnixEpoch::now(),
                ),
            ))
        };
        let own = machine.own_user_id().to_owned();
        for flow in ["own1", "own2", "own3"] {
            machine.receive_any_event(&from(own.as_str(), flow)).await.unwrap();
        }
        for flow in 0..30 {
            let flow = format!("flow{flow}");
            machine.receive_any_event(&from("@eve:example.org", &flow)).await.unwrap();
        }
        assert_eq!(machine.early_requests.read().len(), 6);
        assert!(machine.has_early_request(bob_id(), "second"));
        for user in 0..30 {
            let user = format!("@eve{user}:example.org");
            machine.receive_any_event(&from(&user, "flow")).await.unwrap();
        }
        assert_eq!(machine.early_requests.read().len(), super::MOST_EARLY_REQUESTS);
        for flow in ["own1", "own2", "own3"] {
            assert!(machine.has_early_request(&own, flow));
        }
        machine.receive_any_event(&ask("second")).await.unwrap();

        // The server doesn't have the keys yet either.
        machine.take_up_early_request(bob_id(), "second").await.unwrap();
        assert!(machine.has_early_request(bob_id(), "second"));
        assert!(machine.get_request(bob_id(), "second").is_none());

        // The keys come.
        let mut changes = Changes::default();
        changes.devices.new.push(crate::DeviceData::from_account(&new_device));
        machine.store.inner().save_changes(changes).await.unwrap();
        for flow in ["first", "second"] {
            machine.take_up_early_request(bob_id(), flow).await.unwrap();
            assert!(!machine.has_early_request(bob_id(), flow));
        }
        assert!(machine.get_request(bob_id(), "first").is_none());
        let taken = machine.get_request(bob_id(), "second").expect("the other one is there");
        assert!(!taken.is_cancelled());
    }

    #[async_test]
    #[cfg_attr(feature = "post-quantum", ignore = "this app always asks first")]
    async fn test_full_flow() {
        let (alice_machine, bob) = setup_verification_machine().await;

        let alice = alice_machine.get_sas(bob.user_id(), bob.flow_id().as_str()).unwrap();

        let request = alice.accept().unwrap();

        let content = OutgoingContent::try_from(request).unwrap();
        let content = AcceptContent::try_from(&content).unwrap().into();

        let (content, request_info) = bob.receive_any_event(alice.user_id(), &content).unwrap();

        let event = wrap_any_to_device_content(bob.user_id(), content);

        assert!(alice_machine.verifications.outgoing_requests().is_empty());
        alice_machine.receive_any_event(&event).await.unwrap();
        assert!(!alice_machine.verifications.outgoing_requests().is_empty());

        let request = alice_machine.verifications.outgoing_requests().first().cloned().unwrap();
        let txn_id = request.request_id().to_owned();
        let content = OutgoingContent::try_from(request).unwrap();
        let content = KeyContent::try_from(&content).unwrap().into();

        alice_machine.mark_request_as_sent(&txn_id);

        assert!(bob.receive_any_event(alice.user_id(), &content).is_none());

        assert!(alice.emoji().is_some());
        // Bob can only show the emoji if it marks the request carrying the
        // m.key.verification.key event as sent.
        assert!(bob.emoji().is_none());
        bob.mark_request_as_sent(&request_info.unwrap().request_id);
        assert!(bob.emoji().is_some());
        assert_eq!(alice.emoji(), bob.emoji());

        let mut requests = alice.confirm().await.unwrap().0;
        assert!(requests.len() == 1);
        let request = requests.pop().unwrap();
        let content = OutgoingContent::try_from(request).unwrap();
        let content = MacContent::try_from(&content).unwrap().into();
        bob.receive_any_event(alice.user_id(), &content);

        let mut requests = bob.confirm().await.unwrap().0;
        assert!(requests.len() == 1);
        let request = requests.pop().unwrap();
        let content = OutgoingContent::try_from(request).unwrap();
        let content = MacContent::try_from(&content).unwrap().into();
        alice.receive_any_event(bob.user_id(), &content);

        assert!(alice.is_done());
        assert!(bob.is_done());
    }

    #[cfg(not(target_os = "macos"))]
    #[expect(clippy::unchecked_time_subtraction)]
    #[async_test]
    #[cfg_attr(feature = "post-quantum", ignore = "this app always asks first")]
    async fn test_timing_out() {
        use std::time::Duration;

        use ruma::time::Instant;

        let (alice_machine, bob) = setup_verification_machine().await;
        let alice = alice_machine.get_sas(bob.user_id(), bob.flow_id().as_str()).unwrap();

        assert!(!alice.timed_out());
        assert!(alice_machine.verifications.outgoing_requests().is_empty());

        // This line panics on macOS, so we're disabled for now.
        alice.set_creation_time(Instant::now() - Duration::from_secs(60 * 15));
        assert!(alice.timed_out());
        assert!(alice_machine.verifications.outgoing_requests().is_empty());
        alice_machine.garbage_collect();
        assert!(!alice_machine.verifications.outgoing_requests().is_empty());
        alice_machine.garbage_collect();
        assert!(alice_machine.verifications.is_empty());
    }

    /// Test to ensure that we cancel both verifications if a second one gets
    /// started while another one is going on.
    #[async_test]
    #[cfg_attr(feature = "post-quantum", ignore = "this app always asks first")]
    async fn test_double_verification_cancellation() {
        let (machine, bob_store) = verification_machine().await;

        let alice_device =
            bob_store.get_device(alice_id(), alice_device_id()).await.unwrap().unwrap();
        let identities = bob_store.get_identities(alice_device).await.unwrap();

        // Start the first sas verification.
        let (bob_sas, start_content) =
            Sas::start(identities.clone(), TransactionId::new(), true, None, None);

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_sas.user_id(), start_content))
            .await
            .unwrap();

        let alice_sas = machine.get_sas(bob_sas.user_id(), bob_sas.flow_id().as_str()).unwrap();

        // We're not yet cancelled.
        assert!(!alice_sas.is_cancelled());

        let second_transaction_id = TransactionId::new();
        let (bob_sas, start_content) =
            Sas::start(identities, second_transaction_id.clone(), true, None, None);
        machine
            .receive_any_event(&wrap_any_to_device_content(bob_sas.user_id(), start_content))
            .await
            .unwrap();

        let second_sas = machine.get_sas(bob_sas.user_id(), bob_sas.flow_id().as_str()).unwrap();

        // Make sure we fetched the new one.
        assert_eq!(second_sas.flow_id().as_str(), second_transaction_id);

        // Make sure both of them are cancelled.
        assert!(alice_sas.is_cancelled());
        assert!(second_sas.is_cancelled());
    }

    /// Test to ensure that we cancel both verification requests if a second one
    /// gets started while another one is going on.
    #[async_test]
    async fn test_double_verification_request_cancellation() {
        let (machine, bob_store) = verification_machine().await;

        // Start the first verification request.
        let flow_id = FlowId::ToDevice("TEST_FLOW_ID".into());

        let bob_request = VerificationRequest::new(
            VerificationCache::new(),
            bob_store.clone(),
            flow_id.clone(),
            alice_id(),
            vec![],
            None,
        );

        let request = bob_request.request_to_device();
        let content: OutgoingContent = request.try_into().unwrap();

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_request.own_user_id(), content))
            .await
            .unwrap();

        let alice_request =
            machine.get_request(bob_request.own_user_id(), bob_request.flow_id().as_str()).unwrap();

        // We're not yet cancelled.
        assert!(!alice_request.is_cancelled());

        let second_transaction_id = TransactionId::new();
        let bob_request = VerificationRequest::new(
            VerificationCache::new(),
            bob_store,
            second_transaction_id.clone().into(),
            alice_id(),
            vec![],
            None,
        );

        let request = bob_request.request_to_device();
        let content: OutgoingContent = request.try_into().unwrap();

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_request.own_user_id(), content))
            .await
            .unwrap();

        let second_request =
            machine.get_request(bob_request.own_user_id(), bob_request.flow_id().as_str()).unwrap();

        // Make sure we fetched the new one.
        assert_eq!(second_request.flow_id().as_str(), second_transaction_id);

        // Not part of the upstream SDK, which cancels both: the same device asks once
        // more, because it was closed in between, so only the newer one counts.
        assert!(alice_request.is_cancelled());
        assert!(!second_request.is_cancelled());
        // Nobody answered him here, so he doesn't hear that this device is connected.
        let says = || machine.outgoing_messages().len();
        assert_eq!(says(), 0);
        #[cfg(feature = "post-quantum")]
        {
            let start = serde_json::json!({
                "type": "m.key.verification.start",
                "sender": bob_id(),
                "content": {
                    "from_device": bob_device_id(), "transaction_id": "nobody_asked",
                    "method": "m.sas.v1", "key_agreement_protocols": ["other"], "hashes": ["other"],
                    "message_authentication_codes": ["other"], "short_authentication_string": ["other"],
                },
            });
            let start: AnyToDeviceEvent = serde_json::from_value(start).unwrap();
            let start = OutgoingContent::ToDevice(start.content().into());
            machine
                .receive_any_event(&wrap_any_to_device_content(bob_id(), start))
                .await
                .unwrap();
            assert_eq!(says(), 0);
            assert!(machine.get_sas(bob_id(), "nobody_asked").is_none());
        }

        // And if both ask at the same moment, each side keeps the same one of the two.
        let (ours, _) =
            machine.request_to_device_verification(bob_request.own_user_id(), vec![], None);
        let ours_stays = ours.flow_id().as_str() < second_request.flow_id().as_str();
        assert_eq!(ours.is_cancelled(), !ours_stays);
        assert_eq!(second_request.is_cancelled(), ours_stays);

        // One more of ours while the first one goes on still cancels both.
        let (more, _) =
            machine.request_to_device_verification(bob_request.own_user_id(), vec![], None);
        if ours_stays {
            assert!(ours.is_cancelled());
            assert!(more.is_cancelled());
        }
    }

    /// Not part of the upstream SDK: nobody has answered our question for a while, and then they ask
    /// themselves. Only their question goes on.
    #[async_test]
    async fn test_their_question_takes_the_place_of_an_old_one_of_ours() {
        let (machine, bob_store) = verification_machine().await;
        let (ours, _) = machine.request_to_device_verification(bob_id(), vec![], None);
        let id = ours.flow_id().as_str().to_owned();
        {
            let mut requests = machine.requests.write();
            let ours = requests.get_mut(bob_id()).and_then(|all| all.get_mut(&id)).unwrap();
            ours.make_older(std::time::Duration::from_secs(60));
        }
        let theirs = VerificationRequest::new(
            VerificationCache::new(),
            bob_store,
            FlowId::ToDevice("THEIRS".into()),
            alice_id(),
            vec![],
            None,
        );
        let content: OutgoingContent = theirs.request_to_device().try_into().unwrap();
        machine.receive_any_event(&wrap_any_to_device_content(bob_id(), content)).await.unwrap();

        assert!(ours.is_cancelled());
        assert!(!machine.get_request(bob_id(), "THEIRS").unwrap().is_cancelled());
    }

    /// Ensure that if a duplicate request is added (i.e. matching user and
    /// flow_id) the existing request is not cancelled and the new one is
    /// ignored
    #[async_test]
    async fn test_ignore_identical_verification_request() {
        let (machine, bob_store) = verification_machine().await;

        // Start the first verification request.
        let flow_id = FlowId::ToDevice("TEST_FLOW_ID".into());

        let bob_request = VerificationRequest::new(
            VerificationCache::new(),
            bob_store.clone(),
            flow_id.clone(),
            alice_id(),
            vec![],
            None,
        );

        let request = bob_request.request_to_device();
        let content: OutgoingContent = request.try_into().unwrap();

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_request.own_user_id(), content))
            .await
            .unwrap();

        let first_request =
            machine.get_request(bob_request.own_user_id(), bob_request.flow_id().as_str()).unwrap();

        // We're not yet cancelled.
        assert!(!first_request.is_cancelled());

        // Bob is adding a second request with the same flow_id as before
        let bob_request = VerificationRequest::new(
            VerificationCache::new(),
            bob_store,
            flow_id.clone(),
            alice_id(),
            vec![],
            None,
        );

        let request = bob_request.request_to_device();
        let content: OutgoingContent = request.try_into().unwrap();

        machine
            .receive_any_event(&wrap_any_to_device_content(bob_request.own_user_id(), content))
            .await
            .unwrap();

        let second_request =
            machine.get_request(bob_request.own_user_id(), bob_request.flow_id().as_str()).unwrap();

        // None of the requests are cancelled
        assert!(!first_request.is_cancelled());
        assert!(!second_request.is_cancelled());
    }

    /// Build an in-room verification request sent by Bob and addressed to
    /// `to`.
    fn in_room_request_from_bob(to: &UserId) -> AnyMessageLikeEvent {
        let content = RoomMessageEventContent::new(MessageType::VerificationRequest(
            VerificationRequest::request(bob_id(), bob_device_id(), to, None),
        ));

        EventFactory::new()
            .room(room_id!("!test:localhost"))
            .sender(bob_id())
            .event(content)
            .event_id(event_id!("$request"))
            .server_ts(MilliSecondsSinceUnixEpoch::now())
            .into_raw::<AnyMessageLikeEvent>()
            .deserialize()
            .unwrap()
    }

    #[async_test]
    async fn test_in_room_verification_request_for_us() {
        let (machine, _) = verification_machine().await;

        let event = in_room_request_from_bob(alice_id());
        machine.receive_any_event(&event).await.unwrap();

        assert!(machine.get_request(bob_id(), "$request").is_some());
    }

    /// Ensure that an in-room verification request that is addressed to
    /// another user is ignored.
    #[async_test]
    async fn test_ignore_in_room_verification_request_for_other_user() {
        let (machine, _) = verification_machine().await;

        let event = in_room_request_from_bob(user_id!("@carol:example.org"));
        machine.receive_any_event(&event).await.unwrap();

        assert!(machine.get_requests(bob_id()).is_empty());
    }
}
