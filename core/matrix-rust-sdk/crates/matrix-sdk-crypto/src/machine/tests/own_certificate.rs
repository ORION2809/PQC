// Copyright 2026 The PQC app contributors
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

//! Tests for how a device gets its own certificate to the server.

use std::{pin::pin, sync::Arc};

use futures_util::FutureExt;
use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, DeviceKeyAlgorithm, DeviceKeyId, TransactionId, UserId,
    api::client::{
        keys::{get_keys, upload_keys},
        sync::sync_events::DeviceLists,
    },
    canonical_json::to_canonical_value,
    device_id, user_id,
};
use serde_json::{Value, json};
use strass::assert_let;
use vodozemac::{Ed25519SecretKey, MlDsaRole, olm::OlmMessage};

use crate::{
    Account, DecryptionSettings, DeviceData, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder,
    TrustRequirement,
    identities::certificate::{HybridSigner, certify_first_version, check},
    machine::test_helpers::bootstrap_requests_to_keys_query_response,
    olm::{PrivateCrossSigningIdentity, SenderData, Session},
    store::{MemoryStore, types::Changes},
    types::{
        DeviceKeys, events::room::encrypted::ToDeviceEncryptedEventContent,
        requests::AnyOutgoingRequest,
    },
};

const CERTIFICATE: &str = "io.github.orion2809.certificate:PHONE";

fn alice() -> &'static UserId {
    user_id!("@alice:localhost")
}

fn phone() -> &'static DeviceId {
    device_id!("PHONE")
}

/// An account that signed up before there were certificates, and what an
/// unmodified server does with its keys.
struct Server {
    store: Arc<MemoryStore>,
    /// The memory store forgets it.
    identity: PrivateCrossSigningIdentity,
    device: Option<Value>,
    master_key: Value,
    self_signing_key: Value,
    user_signing_key: Value,
    /// Throws certificates away.
    drops: bool,
    /// Doesn't answer uploads, though it keeps what's in them.
    silent: bool,
    /// Doesn't tell the user that their devices changed.
    quiet: bool,
    /// The device's keys as they were sent.
    uploaded: Option<Value>,
    /// Has to tell the user that their devices changed.
    changed: bool,
    /// How many uploads had a certificate in them.
    certificates: usize,
    /// How many one-time keys came with the last one.
    keys_with_certificate: usize,
    queries: usize,
}

impl Server {
    async fn with_account() -> Self {
        let store = Arc::new(MemoryStore::new());
        let machine = open(&store).await;
        let requests = machine.bootstrap_cross_signing(false).await.unwrap();
        let keys = requests.upload_signing_keys_req;
        machine.receive_cross_signing_upload_response().await.unwrap();

        let mut server = Self {
            store,
            identity: machine.store().private_identity().lock().await.clone(),
            device: None,
            master_key: json!(keys.master_key),
            self_signing_key: json!(keys.self_signing_key),
            user_signing_key: json!(keys.user_signing_key),
            drops: true,
            silent: false,
            quiet: false,
            uploaded: None,
            changed: false,
            certificates: 0,
            keys_with_certificate: 0,
            queries: 0,
        };
        server.meet(&machine).await;
        server.meet(&machine).await;
        assert!(!has_certificate(&machine).await);
        (server.drops, server.certificates, server.queries) = (false, 0, 0);

        server
    }

    /// The app starts.
    async fn start(&self) -> OlmMachine {
        let machine = open(&self.store).await;
        *machine.store().private_identity().lock().await = self.identity.clone();
        machine
    }

    fn certificate(&self) -> Option<&Value> {
        self.device.as_ref()?["signatures"][alice().as_str()].get(CERTIFICATE)
    }

    /// One answer to `/sync`, and all that the app asks after it.
    async fn meet(&mut self, machine: &OlmMachine) {
        let mut lists = DeviceLists::new();
        if std::mem::take(&mut self.changed) {
            lists.changed.push(alice().to_owned());
        }
        let changes = EncryptionSyncChanges {
            to_device_events: vec![],
            changed_devices: &lists,
            one_time_keys_counts: &Default::default(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let settings =
            DecryptionSettings { sender_device_trust_requirement: TrustRequirement::Untrusted };
        machine.receive_sync_changes(changes, &settings).await.unwrap();

        for request in machine.outgoing_requests().await.unwrap() {
            match request.request() {
                AnyOutgoingRequest::KeysUpload(upload) => {
                    if let Some(device) = &upload.device_keys {
                        self.keys_with_certificate = upload.one_time_keys.len();
                        self.receive(json!(device));
                    }
                    if !self.silent {
                        let response = upload_keys::v3::Response::new(
                            [("signed_curve25519".into(), 50u32.into())].into(),
                        );
                        machine
                            .mark_request_as_sent(request.request_id(), &response)
                            .await
                            .unwrap();
                    }
                }
                AnyOutgoingRequest::KeysQuery(_) => {
                    self.queries += 1;
                    let response: get_keys::v3::Response = ruma_response_from_json(&json!({
                        "device_keys": { alice(): { phone(): self.device } },
                        "master_keys": { alice(): self.master_key },
                        "self_signing_keys": { alice(): self.self_signing_key },
                        "user_signing_keys": { alice(): self.user_signing_key },
                    }));
                    machine.mark_request_as_sent(request.request_id(), &response).await.unwrap();
                }
                _ => {}
            }
        }
    }

    fn receive(&mut self, mut device: Value) {
        self.uploaded = Some(device.clone());
        let signatures = device["signatures"][alice().as_str()].as_object_mut().unwrap();
        self.certificates += usize::from(signatures.contains_key(CERTIFICATE));
        if self.drops {
            signatures.remove(CERTIFICATE);
        }
        // It notices only what isn't the same as before.
        self.changed = !self.quiet && (self.device.as_ref() != Some(&device) || self.drops);
        self.device = Some(device);
    }
}

async fn open(store: &Arc<MemoryStore>) -> OlmMachine {
    OlmMachineBuilder::new(alice(), phone()).with_crypto_store(store.clone()).build().await.unwrap()
}

async fn has_certificate(machine: &OlmMachine) -> bool {
    let device = machine.get_device(alice(), phone(), None).await.unwrap().unwrap();
    let owner = machine.get_identity(alice(), None).await.unwrap().unwrap().own().unwrap();
    check(device.as_device_keys(), owner.master_key(), owner.self_signing_key()).is_ok()
}

#[async_test]
async fn test_a_new_account_has_a_certificate_from_the_start() {
    let machine = OlmMachine::new(alice(), phone()).await;
    let requests = machine.bootstrap_cross_signing(false).await.unwrap();
    let response = bootstrap_requests_to_keys_query_response(requests);
    let device: DeviceKeys =
        response.device_keys[alice()][phone()].deserialize_as_unchecked().unwrap();
    let identity = machine.store().private_identity().lock().await.to_public_identity().await;
    let identity = identity.unwrap();
    check(&device, identity.master_key(), identity.self_signing_key()).unwrap();

    // Others keep all but the certificate.
    let bob = OlmMachine::new(user_id!("@bob:localhost"), device_id!("BOB")).await;
    bob.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
    let seen = bob.get_device(alice(), phone(), None).await.unwrap().unwrap();
    assert!(seen.is_cross_signed_by_owner());
    assert_eq!(seen.as_device_keys(), &device.without_certificate());
}

#[async_test]
async fn test_a_known_account_gets_a_certificate_once() {
    let mut server = Server::with_account().await;
    let before = server.device.clone().unwrap();

    // It looks at what the server has, uploads, and sees that it's there.
    let machine = server.start().await;
    for _ in 0..6 {
        server.meet(&machine).await;
    }
    assert!(has_certificate(&machine).await);
    assert_eq!((server.certificates, server.queries), (1, 2));

    // All else in the device's keys is as it was, or it would lose its approval.
    let mut after = server.device.clone().unwrap();
    let own = after["signatures"][alice().as_str()].as_object_mut().unwrap();
    own.remove(CERTIFICATE).unwrap();
    assert_eq!(after, before);

    // The next time the app starts it looks once and finds it.
    let machine = server.start().await;
    for _ in 0..6 {
        server.meet(&machine).await;
    }
    assert_eq!((server.certificates, server.queries), (1, 3));
}

#[async_test]
async fn test_a_device_that_was_just_approved_shows_its_certificate_at_once() {
    let mut server = Server::with_account().await;
    // Nothing to show before the private keys are here.
    let machine = open(&server.store).await;
    assert!(machine.approved_device_keys().await.unwrap().is_none());

    let machine = server.start().await;
    let request = machine.approved_device_keys().await.unwrap().unwrap();
    server.receive(json!(request.device_keys.unwrap()));
    assert!(server.certificate().is_some());

    // The next syncs find it there.
    for _ in 0..4 {
        server.meet(&machine).await;
    }
    assert!(has_certificate(&machine).await);
    assert_eq!(server.certificates, 1);
}

#[async_test]
async fn test_a_lost_certificate_comes_back() {
    let mut server = Server::with_account().await;
    let old = server.device.clone();
    let machine = server.start().await;
    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert!(server.certificate().is_some());

    // The server has an older state again, and says nothing of it.
    server.device = old;
    server.changed = false;
    let machine = server.start().await;
    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert!(server.certificate().is_some());
    assert_eq!(server.certificates, 2);
}

#[async_test]
async fn test_a_server_that_drops_it_is_not_asked_forever() {
    let mut server = Server::with_account().await;
    server.drops = true;

    for run in 1..=2 {
        let machine = server.start().await;
        for _ in 0..20 {
            server.meet(&machine).await;
        }
        assert_eq!(server.certificates, 3 * run);
        assert!(machine.own_certificate_refused().get());
        assert!(
            machine
                .get_device(alice(), phone(), None)
                .await
                .unwrap()
                .unwrap()
                .is_cross_signed_by_owner()
        );
    }

    // Nor one that never answers.
    server.silent = true;
    server.certificates = 0;
    let machine = server.start().await;
    for _ in 0..30 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 20);
}

/// The app looks for itself, and says so when others can't see its certificate.
#[async_test]
async fn test_a_server_can_not_drop_it_unseen() {
    let mut server = Server::with_account().await;
    server.drops = true;
    server.quiet = true;
    let machine = server.start().await;
    let refused = machine.own_certificate_refused();

    while server.certificates < 3 {
        assert!(!refused.get());
        server.meet(&machine).await;
    }
    // It asks, and looks at the answer.
    server.meet(&machine).await;
    server.meet(&machine).await;
    assert!(refused.get());

    // Another device of ours had more luck, or someone repaired the server.
    server.device = server.uploaded.clone();
    server.quiet = false;
    server.changed = true;
    server.meet(&machine).await;
    server.meet(&machine).await;
    assert!(!refused.get());
    assert!(has_certificate(&machine).await);
}

/// The app stops its work with the server often, and starts it again. Then
/// some requests are never sent.
#[async_test]
async fn test_requests_that_were_not_sent_are_made_again() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    server.meet(&machine).await;

    let mut same = Vec::new();
    for _ in 0..4 {
        for request in machine.outgoing_requests().await.unwrap() {
            if let AnyOutgoingRequest::KeysUpload(upload) = request.request() {
                same.push(json!(upload.device_keys));
            }
        }
    }
    assert_eq!(same.len(), 4);
    assert!(same.iter().all(|keys| keys == &same[0]));

    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 1);
    assert_eq!(server.device.as_ref(), Some(&same[0]));
    assert!(has_certificate(&machine).await);
}

/// Several tasks of the app ask for requests at the same time. One of them
/// waits for the account that another one holds, and must not hold up that one.
#[async_test]
async fn test_nobody_waits_for_each_other() {
    let server = Server::with_account().await;
    let machine = server.start().await;
    let cache = machine.store().cache().await.unwrap();
    let account = cache.account().await.unwrap();

    // Once someone wants to write, nobody else can read.
    let mut writer = pin!(machine.store().transaction());
    assert!(writer.as_mut().now_or_never().is_none());
    let mut other = pin!(machine.ask_for_own_keys_once());
    assert!(other.as_mut().now_or_never().is_none());

    machine.received_own_keys().now_or_never().unwrap();
    let shown = machine.shown_own_keys().now_or_never().unwrap().unwrap().unwrap();
    let id = TransactionId::new();
    let mut request = None;
    machine.add_own_certificate(&account, shown, &id, &mut request).now_or_never().unwrap();
    assert!(request.is_some());
    machine.uploaded_own_keys(&id).now_or_never().unwrap();
}

/// The app stops before it hears whether the upload arrived.
#[async_test]
async fn test_it_does_not_matter_when_the_app_stops() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    server.meet(&machine).await;
    server.silent = true;
    server.meet(&machine).await;
    assert_eq!(server.certificates, 1);
    server.silent = false;

    let machine = server.start().await;
    for _ in 0..4 {
        server.meet(&machine).await;
    }
    assert!(has_certificate(&machine).await);
    assert_eq!(server.certificates, 1);
}

/// A valid certificate with other ML-DSA keys in it is replaced.
#[async_test]
async fn test_a_certificate_with_other_keys_is_replaced() {
    let mut server = Server::with_account().await;
    let mut device: DeviceKeys = serde_json::from_value(server.device.clone().unwrap()).unwrap();
    let other = Account::with_device_id(alice(), phone());
    let key = other.ml_dsa_65_key().unwrap();
    server.identity.certify_device(&mut device, &key).await.unwrap();
    server.device = Some(json!(device));

    let machine = server.start().await;
    server.meet(&machine).await;
    assert!(has_certificate(&machine).await);
    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 1);
    assert_ne!(server.device, Some(json!(device)));
    assert!(has_certificate(&machine).await);
}

/// A certificate of the first version is replaced, in the same request that
/// brings the one-time keys which the new one promises.
#[async_test]
async fn test_a_certificate_of_the_first_version_is_replaced() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    let key = machine
        .store()
        .with_transaction(async |tr| {
            let account = tr.account().await?;
            account.mark_keys_as_published();
            account.sign_keys_once();
            Ok(account.ml_dsa_65_key().unwrap())
        })
        .await
        .unwrap();
    let mut device: DeviceKeys = serde_json::from_value(server.device.clone().unwrap()).unwrap();
    let seed = |key: &str| Ed25519SecretKey::from_base64(key).unwrap();
    let master = server.identity.master_key.lock().await.as_ref().unwrap().export_seed();
    let self_signing =
        server.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed();
    certify_first_version(
        &mut device,
        &key,
        &HybridSigner::new(&seed(&master), MlDsaRole::Master),
        &HybridSigner::new(&seed(&self_signing), MlDsaRole::SelfSigning),
    )
    .unwrap();
    server.device = Some(json!(device));

    // The server showed its keys, but no answer to a sync came yet.
    machine.received_own_keys().await;
    for request in machine.outgoing_requests().await.unwrap() {
        assert!(!matches!(request.request(), AnyOutgoingRequest::KeysUpload(_)));
    }

    let machine = server.start().await;
    for _ in 0..6 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 1);
    assert_eq!(server.keys_with_certificate, 50);
    assert!(has_certificate(&machine).await);
    assert!(machine.store().get_own_device().await.unwrap().hybrid().unwrap().signs_keys);
}

/// The certificate vouches for all the device says of itself. So the device
/// doesn't take that from the server, even with signatures that look right.
#[async_test]
async fn test_only_what_the_device_says_itself_is_certified() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    let mut device: DeviceKeys = serde_json::from_value(server.device.clone().unwrap()).unwrap();
    device.algorithms.push("m.made.up".into());
    device.signatures.clear();
    let signature = {
        let cache = machine.store().cache().await.unwrap();
        let account = cache.account().await.unwrap();
        account.sign_json(to_canonical_value(&device).unwrap()).unwrap()
    };
    device.signatures.add_signature(
        alice().to_owned(),
        DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, phone()),
        signature,
    );
    let identity = machine.store().private_identity().lock().await.clone();
    identity.sign_device_keys(&mut device).await.unwrap();
    server.device = Some(json!(device));

    for _ in 0..6 {
        server.meet(&machine).await;
    }
    let seen = machine.get_device(alice(), phone(), None).await.unwrap().unwrap();
    assert!(seen.is_cross_signed_by_owner() && seen.algorithms().contains(&"m.made.up".into()));
    assert_eq!(server.certificates, 0);
}

#[async_test]
async fn test_without_the_master_key_there_is_no_certificate() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    let identity = machine.store().private_identity().lock().await.clone();
    let seed = identity.master_key.lock().await.take().unwrap().export_seed();
    for _ in 0..6 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 0);

    // It makes one as soon as it gets the key.
    identity.import_secrets_unchecked(Some(&seed), None, None).await.unwrap();
    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 1);
    assert!(has_certificate(&machine).await);
}

/// Private keys of an identity that others don't see are no use.
#[async_test]
async fn test_the_certificate_is_for_the_public_identity() {
    let mut server = Server::with_account().await;
    let machine = server.start().await;
    server.meet(&machine).await;
    let other = PrivateCrossSigningIdentity::new(alice().to_owned());
    let changes = Changes { private_identity: Some(other.clone()), ..Default::default() };
    machine.store().save_changes(changes).await.unwrap();
    *machine.store().private_identity().lock().await = other;
    for _ in 0..3 {
        server.meet(&machine).await;
    }
    assert_eq!(server.certificates, 0);
}

/// Every Olm message names the sending device, and so does what is stored of a
/// session's sender. The certificate would make each of them many times bigger.
#[async_test]
async fn test_messages_do_not_carry_the_certificate() {
    let alice = Account::with_device_id(alice(), phone());
    let mut bob = Account::with_device_id(user_id!("@bob:localhost"), device_id!("BOB"));
    let alice_keys = certified(&alice).await;
    let bob_keys = certified(&bob).await;
    assert!(size(&alice_keys) > 17_000);

    bob.generate_one_time_keys(1);
    let keys = bob.signed_one_time_keys();
    let bob_device = DeviceData::from_account(&bob);
    let mut session =
        alice.create_outbound_session(&bob_device, &keys, alice_keys.clone()).unwrap();
    let message = session.encrypt(&bob_device, "m.dummy", json!({}), None).await.unwrap();
    assert!(message.json().get().len() < 8_000);

    let ToDeviceEncryptedEventContent::OlmV3Curve25519MlKemAesSha2(message) =
        message.deserialize().unwrap()
    else {
        panic!("Another algorithm");
    };
    assert_let!(OlmMessage::PreKey(message) = message.ciphertext);
    let answering = bob
        .create_inbound_session(alice.identity_keys().curve25519, bob_keys, &message)
        .unwrap()
        .session;
    let restored = Session::from_pickle(alice_keys.clone(), session.pickle().await).unwrap();
    for session in [session, answering, restored] {
        assert!(size(&session.our_device_keys) < 1_000);
        session.our_device_keys.check_self_signature().unwrap();
    }

    assert_let!(SenderData::DeviceInfo { device_keys, .. } = SenderData::device_info(alice_keys));
    assert!(size(&device_keys) < 1_000);
}

async fn certified(account: &Account) -> DeviceKeys {
    let identity = PrivateCrossSigningIdentity::new(account.user_id().to_owned());
    let mut keys = account.device_keys();
    identity.certify_device(&mut keys, &account.ml_dsa_65_key().unwrap()).await.unwrap();
    keys
}

fn size(keys: &DeviceKeys) -> usize {
    serde_json::to_string(keys).unwrap().len()
}
