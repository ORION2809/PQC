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

//! Tests for Olm sessions that are signed with ML-DSA, and for messages that
//! wait until the server has shown the certificate of their sender's device.

use std::{collections::BTreeMap, sync::Arc};

use matrix_sdk_common::deserialized_responses::{ProcessedToDeviceEvent, VerificationState};
use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, TransactionId, UserId, api::client::keys::claim_keys::v3::Response as ClaimResponse,
    assign, device_id, events::AnyToDeviceEvent, room_id, serde::Raw, user_id,
};
use serde_json::{Value, json};
use vodozemac::{
    Ed25519SecretKey, LabelledMessage, MlDsa65SecretKey, MlDsa65Signature, MlDsaRole,
    olm::OlmMessage,
};

use crate::{
    Account, CollectStrategy, DecryptionSettings, DeviceData, EncryptionSettings,
    EncryptionSyncChanges, OlmMachine, OlmMachineBuilder, TrustRequirement,
    identities::certificate::testing::require_certificates,
    olm::{PrivateCrossSigningIdentity, Session, SessionProof},
    store::{
        CryptoStore, MemoryStore,
        types::{Changes, DeviceChanges, PendingChanges},
    },
    types::{
        DeviceKeys, HYBRID_ONE_TIME_KEY_ALGORITHM,
        events::room::encrypted::{EncryptedToDeviceEvent, ToDeviceEncryptedEventContent},
        requests::AnyOutgoingRequest,
    },
};

const SIGNATURE: &str = "io.github.orion2809.session_signature";
const PROVEN: &str = "io.github.orion2809.session_proven";
/// Stands for the key of a call: something that only approved devices may send.
const CALL_KEY: &str = "org.example.call_key";

pub(super) fn alice() -> &'static UserId {
    user_id!("@alice:localhost")
}

pub(super) fn bob() -> &'static UserId {
    user_id!("@bob:localhost")
}

/// Someone with one device, and what the server has of them.
pub(super) struct Person {
    pub(super) machine: OlmMachine,
    pub(super) store: Arc<MemoryStore>,
    pub(super) identity: PrivateCrossSigningIdentity,
}

impl Person {
    pub(super) async fn new(user: &UserId) -> Self {
        let store = Arc::new(MemoryStore::new());
        let machine = open(user, &store).await;
        machine.bootstrap_cross_signing(false).await.unwrap();
        let identity = machine.store().private_identity().lock().await.clone();
        let person = Self { machine, store, identity };
        person.make_keys().await;
        person
    }

    /// A few one-time keys. The usual 50 take long to sign in a test.
    pub(super) async fn make_keys(&self) {
        let mut transaction = self.machine.store().transaction().await;
        let account = transaction.account().await.unwrap();
        account.generate_one_time_keys(2);
        account.generate_fallback_key_if_needed();
        transaction.commit().await.unwrap();
    }

    /// The server has this device's keys, so they needn't be signed for it any
    /// more. Nobody can claim one then.
    pub(super) async fn has_uploaded(&self) {
        let mut transaction = self.machine.store().transaction().await;
        let account = transaction.account().await.unwrap();
        account.mark_as_shared();
        account.mark_keys_as_published();
        transaction.commit().await.unwrap();
    }

    /// Another approved device of the same person.
    pub(super) async fn another_device(&self, name: &DeviceId) -> Self {
        let store = Arc::new(MemoryStore::new());
        let machine = open_device(self.user(), name, &store).await;
        *machine.store().private_identity().lock().await = self.identity.clone();
        Self { machine, store, identity: self.identity.clone() }
    }

    /// The app is closed and opened again.
    pub(super) async fn restart(&mut self) {
        self.machine = open_device(self.user(), self.machine.device_id(), &self.store).await;
        // The memory store forgets it.
        *self.machine.store().private_identity().lock().await = self.identity.clone();
    }

    pub(super) fn user(&self) -> &UserId {
        self.machine.user_id()
    }

    pub(super) async fn account(&self) -> Account {
        let cache = self.machine.store().cache().await.unwrap();
        let account = cache.account().await.unwrap();
        account.deep_clone()
    }

    pub(super) async fn device_keys(&self, certificate: bool) -> DeviceKeys {
        let account = self.account().await;
        let mut keys = account.device_keys();
        self.identity.sign_device_keys(&mut keys).await.unwrap();
        if certificate {
            let key = account.ml_dsa_65_key().unwrap();
            self.identity.certify_device(&mut keys, &key).await.unwrap();
        }
        keys
    }

    /// The server shows this person to someone.
    pub(super) async fn show_to(&self, other: &Self, certificate: bool) {
        let public = self.identity.to_public_identity().await.unwrap();
        let keys = self.device_keys(certificate).await;
        let response =
            ruma_response_from_json::<ruma::api::client::keys::get_keys::v3::Response>(&json!({
                "device_keys": { self.user(): { keys.device_id.as_str(): keys } },
                "master_keys": { self.user(): public.master_key() },
                "self_signing_keys": { self.user(): public.self_signing_key() },
            }));
        other.machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
    }

    /// The other device as this app knows it.
    pub(super) async fn device_of(&self, other: &Self) -> DeviceData {
        let device = self.machine.get_device(other.user(), other.machine.device_id(), None).await;
        device.unwrap().unwrap().inner
    }

    /// Get a session with the other one, if the app wants one.
    pub(super) async fn open_session_with(&self, other: &Self) -> bool {
        let users = [other.user()];
        let request = self.machine.get_missing_sessions(users.into_iter()).await.unwrap();
        let Some((id, request)) = request else { return false };
        let theirs = request.one_time_keys.get(other.user());
        let Some(algorithm) = theirs.and_then(|keys| keys.get(other.machine.device_id())) else {
            return false;
        };

        let (_, one_time_keys, fallback_keys) = other.account().await.keys_for_upload();
        let (key_id, key) = one_time_keys
            .into_iter()
            .chain(fallback_keys)
            .find(|(id, _)| id.algorithm() == *algorithm)
            .unwrap();
        let keys = BTreeMap::from([(key_id, key)]);
        let devices = BTreeMap::from([(other.machine.device_id().to_owned(), keys)]);
        let response = ClaimResponse::new(BTreeMap::from([(other.user().to_owned(), devices)]));
        self.machine.mark_request_as_sent(&id, &response).await.unwrap();
        true
    }

    /// Get a session with a device of our own that has asked for something.
    pub(super) async fn open_session_with_device(&self, other: &Self) -> bool {
        self.sync(vec![]).await;
        self.open_session_with(other).await
    }

    /// Encrypt something like the app does.
    pub(super) async fn write(
        &self,
        other: &Self,
        kind: &str,
        content: Value,
    ) -> Raw<AnyToDeviceEvent> {
        self.open_session_with(other).await;
        let device = self.device_of(other).await;
        let store = self.machine.store().crypto_store();
        let (_, content, _) = device.encrypt(&store, kind, content).await.unwrap();
        event(self.user(), &content)
    }

    /// Share the key of a chat like the app does. Returns its session ID too.
    pub(super) async fn share_room_key(&self, other: &Self) -> (Raw<AnyToDeviceEvent>, String) {
        self.open_session_with(other).await;
        let settings = assign!(EncryptionSettings::default(), {
            sharing_strategy: CollectStrategy::IdentityBasedStrategy,
        });
        let room = room_id!("!room:localhost");
        self.machine.discard_room_key(room).await.unwrap();
        let users = [other.user()];
        let requests =
            self.machine.share_room_key(room, users.into_iter(), settings).await.unwrap();
        let content = requests[0].messages[other.user()].values().next().unwrap().clone();
        for request in &requests {
            self.machine.mark_request_as_sent(&request.txn_id, &empty_answer()).await.unwrap();
        }
        let manager = &self.machine.inner.group_session_manager;
        let session = manager.get_outbound_group_session(room).unwrap();
        (event(self.user(), &content), session.session_id().to_owned())
    }

    pub(super) async fn has_room_key(&self, session: &str) -> bool {
        let room = room_id!("!room:localhost");
        self.machine.store().get_inbound_group_session(room, session).await.unwrap().is_some()
    }

    pub(super) async fn sync(
        &self,
        events: Vec<Raw<AnyToDeviceEvent>>,
    ) -> Vec<ProcessedToDeviceEvent> {
        let changes = EncryptionSyncChanges {
            to_device_events: events,
            changed_devices: &Default::default(),
            one_time_keys_counts: &Default::default(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        self.machine.receive_sync_changes(changes, &settings()).await.unwrap().0
    }

    /// Open one message and return it as the app sees it.
    pub(super) async fn read(&self, event: Raw<AnyToDeviceEvent>) -> Option<Value> {
        let [event] = self.sync(vec![event]).await.try_into().unwrap();
        opened(event)
    }

    /// What is in a message, with what the app doesn't get to see. Changes
    /// nothing.
    pub(super) async fn look_into(&self, from: &Self, event: &Raw<AnyToDeviceEvent>) -> Value {
        let event: EncryptedToDeviceEvent = event.deserialize_as_unchecked().unwrap();
        let ToDeviceEncryptedEventContent::OlmV3Curve25519MlKemAesSha2(content) = event.content
        else {
            panic!("another algorithm")
        };
        let mut account = self.account().await;
        for session in self.sessions_with(from).await {
            let copy = Session::from_pickle(account.device_keys(), session.pickle().await);
            if let Ok(plaintext) = copy.unwrap().decrypt(&content.ciphertext).await {
                return serde_json::from_str(&plaintext).unwrap();
            }
        }
        let OlmMessage::PreKey(message) = content.ciphertext else { panic!("no session") };
        let keys = account.device_keys();
        let result = account.create_inbound_session(content.sender_key, keys, &message).unwrap();
        serde_json::from_str(&result.plaintext).unwrap()
    }

    pub(super) async fn sessions_with(&self, other: &Self) -> Vec<Session> {
        let key = other.machine.identity_keys().curve25519.to_base64();
        let sessions = self.machine.store().get_sessions(&key).await.unwrap();
        let sessions = sessions.unwrap().lock().await.clone();
        sessions
    }

    pub(super) async fn proofs_of(&self, other: &Self) -> Vec<SessionProof> {
        self.sessions_with(other).await.iter().map(Session::proof).collect()
    }

    /// The one-time key that the next one who asks for it would get.
    async fn forger_of(&self, victim: &Self) -> Forger {
        let account = victim.account().await;
        let mut to = DeviceData::try_from(&self.device_keys(true).await).unwrap();
        to.set_hybrid(None);
        Forger { account, to }
    }
}

/// Someone who has all of a device's Ed25519 and X25519 keys, and not the seed.
struct Forger {
    account: Account,
    to: DeviceData,
}

impl Forger {
    async fn session(&self, to: &Person) -> Session {
        let (_, _, keys) = to.account().await.keys_for_upload();
        let key = keys
            .into_iter()
            .find(|(_, key)| {
                let key: Value = key.deserialize_as_unchecked().unwrap();
                key["signatures"][to.user().as_str()].as_object().unwrap().len() == 1
            })
            .unwrap();
        let keys = BTreeMap::from([key]);
        self.account.create_outbound_session(&self.to, &keys, self.account.device_keys()).unwrap()
    }

    async fn write(
        &self,
        session: &mut Session,
        kind: &str,
        content: Value,
        key: Option<&MlDsa65SecretKey>,
    ) -> Raw<AnyToDeviceEvent> {
        let content = session.encrypt_and_sign(&self.to, kind, content, None, key).await.unwrap();
        event(self.account.user_id(), &content)
    }
}

pub(super) async fn open(user: &UserId, store: &Arc<MemoryStore>) -> OlmMachine {
    open_device(user, device_id!("PHONE"), store).await
}

async fn open_device(user: &UserId, name: &DeviceId, store: &Arc<MemoryStore>) -> OlmMachine {
    let builder = OlmMachineBuilder::new(user, name);
    builder.with_crypto_store(store.clone()).build().await.unwrap()
}

pub(super) fn settings() -> DecryptionSettings {
    DecryptionSettings { sender_device_trust_requirement: TrustRequirement::CrossSigned }
}

fn empty_answer() -> ruma::api::client::to_device::send_event_to_device::v3::Response {
    ruma::api::client::to_device::send_event_to_device::v3::Response::new()
}

fn event<T>(sender: &UserId, content: &Raw<T>) -> Raw<AnyToDeviceEvent> {
    let event = json!({ "sender": sender, "type": "m.room.encrypted", "content": content });
    Raw::new(&event).unwrap().cast_unchecked()
}

fn opened(event: ProcessedToDeviceEvent) -> Option<Value> {
    match event {
        ProcessedToDeviceEvent::Decrypted { raw, encryption_info } => {
            assert!(!matches!(
                encryption_info.verification_state,
                VerificationState::Unverified(
                    matrix_sdk_common::deserialized_responses::VerificationLevel::UnsignedDevice
                )
            ));
            Some(raw.deserialize_as_unchecked().unwrap())
        }
        ProcessedToDeviceEvent::UnableToDecrypt { .. } => None,
        other => panic!("{other:?}"),
    }
}

/// Alice and Bob have the new app, and the server showed them to each other.
pub(super) async fn both() -> (Person, Person) {
    require_certificates();
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;
    (alice, bob)
}

#[async_test]
async fn test_a_session_is_signed_until_the_other_side_knows() {
    let (alice, bob) = both().await;

    // As long as Alice didn't answer each message has the signature.
    for number in 0..2 {
        let message = bob.write(&alice, CALL_KEY, json!({ "number": number })).await;
        let first = alice.look_into(&bob, &message).await;
        assert!(first[SIGNATURE].is_string() && first[PROVEN] == true);
        // The app gets the message without them.
        let first = alice.read(message).await.unwrap();
        assert_eq!(first["content"]["number"], number);
        assert!(first.get(SIGNATURE).is_none() && first.get(PROVEN).is_none());
    }
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa]);

    // Her one-time key proved her, so she doesn't need to sign.
    let message = alice.write(&bob, CALL_KEY, json!({})).await;
    let answer = bob.look_into(&alice, &message).await;
    assert!(answer.get(SIGNATURE).is_none() && answer[PROVEN] == true);
    assert!(bob.read(message).await.is_some());
    assert_eq!(bob.sessions_with(&alice).await.len(), 1);
    let message = bob.write(&alice, CALL_KEY, json!({})).await;
    let next = alice.look_into(&bob, &message).await;
    assert!(next.get(SIGNATURE).is_none() && next[PROVEN] == true);
    assert!(alice.read(message).await.is_some());
}

/// The signature is over just these bytes, so that another app could make it.
#[async_test]
async fn test_what_a_session_signature_covers() {
    let (alice, bob) = both().await;
    let message = bob.write(&alice, CALL_KEY, json!({})).await;
    let signature = alice.look_into(&bob, &message).await[SIGNATURE].as_str().unwrap().to_owned();
    let signature = MlDsa65Signature::from_base64(&signature).unwrap();
    let session = bob.sessions_with(&alice).await.remove(0);
    let (alices, bobs) = (alice.machine.identity_keys(), bob.machine.identity_keys());
    let fields: [&[u8]; 9] = [
        b"@bob:localhost",
        b"PHONE",
        bobs.ed25519.as_bytes(),
        bobs.curve25519.as_bytes(),
        b"@alice:localhost",
        b"PHONE",
        alices.ed25519.as_bytes(),
        alices.curve25519.as_bytes(),
        session.session_id().as_bytes(),
    ];
    let key = bob.account().await.ml_dsa_65_key().unwrap();
    let is_over = |fields: &[&[u8]]| {
        key.public_key().verify(&LabelledMessage::new("session", fields), &signature).is_ok()
    };
    assert!(is_over(&fields));
    assert!(!is_over(&fields[..8]));
}

/// What the two sides know is still there after a restart.
#[async_test]
async fn test_a_signed_session_is_remembered() {
    let (mut alice, mut bob) = both().await;
    assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
    alice.restart().await;
    bob.restart().await;
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa]);
    let message = alice.write(&bob, CALL_KEY, json!({})).await;
    assert!(bob.look_into(&alice, &message).await.get(SIGNATURE).is_none());
    assert!(bob.read(message).await.is_some());
    assert_eq!(alice.sessions_with(&bob).await.len(), 1);
}

/// Bob's Ed25519 and X25519 keys aren't enough to speak for him.
#[async_test]
async fn test_a_session_needs_the_signature_of_the_device() {
    let (alice, bob) = both().await;
    let forger = alice.forger_of(&bob).await;
    let bobs_key = forger.account.ml_dsa_65_key().unwrap();
    let alices_key = alice.account().await.ml_dsa_65_key().unwrap();
    let another_key = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Device);
    // The right seed in another role.
    let bobs_seed = Ed25519SecretKey::from_base64(
        &bob.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
    );
    let bobs_other_key = bobs_seed.unwrap().ml_dsa_65(MlDsaRole::Master);

    let group = bob.account().await.create_group_session_pair_with_defaults(room_id!("!r:x")).await;
    let room_key = serde_json::to_value(group.0.as_content().await).unwrap();
    let secret = json!({ "request_id": "1", "secret": "c2VjcmV0" });
    let things = [
        (CALL_KEY, json!({})),
        ("m.room_key", room_key),
        ("m.secret.send", secret),
        ("m.dummy", json!({})),
    ];

    for key in [None, Some(&another_key), Some(&alices_key), Some(&bobs_other_key)] {
        let mut session = forger.session(&alice).await;
        for (kind, content) in &things {
            let message = forger.write(&mut session, kind, content.clone(), key).await;
            assert_eq!(alice.read(message).await, None, "{kind}");
        }
    }
    let stored = alice.machine.store().get_inbound_group_sessions().await.unwrap();
    assert!(stored.is_empty());
    assert!(alice.proofs_of(&bob).await.iter().all(|proof| *proof == SessionProof::Missing));
    // Nothing goes to whoever that was.
    assert!(alice.open_session_with(&bob).await);

    // It's the signature that was missing, and nothing else.
    let mut session = forger.session(&alice).await;
    let message = forger.write(&mut session, CALL_KEY, json!({}), None).await;
    assert_eq!(alice.read(message).await, None);
    let message = forger.write(&mut session, CALL_KEY, json!({}), Some(&bobs_key)).await;
    assert!(alice.read(message).await.is_some());
}

/// A signature is for one session, one direction and one recipient.
#[async_test]
async fn test_a_signature_of_another_session_does_not_count() {
    let (alice, bob) = both().await;
    let forger = alice.forger_of(&bob).await;
    let message = bob.write(&alice, CALL_KEY, json!({})).await;
    let good = alice.look_into(&bob, &message).await;
    assert!(alice.read(message).await.is_some());
    // Alice has signed something for Bob too.
    let mut session = alice
        .account()
        .await
        .create_outbound_session(
            &DeviceData::try_from(&bob.device_keys(true).await).unwrap(),
            &bob.account().await.signed_fallback_keys().into_iter().take(1).collect(),
            alice.account().await.device_keys(),
        )
        .unwrap();
    let key = alice.account().await.ml_dsa_65_key().unwrap();
    let to_bob = alice.device_of(&bob).await;
    let content =
        session.encrypt_and_sign(&to_bob, CALL_KEY, json!({}), None, Some(&key)).await.unwrap();
    let hers = bob.look_into(&alice, &event(alice.user(), &content)).await;

    for signature in [good[SIGNATURE].clone(), hers[SIGNATURE].clone(), json!(""), json!(7)] {
        assert!(!signature.is_null());
        let mut session = forger.session(&alice).await;
        let plaintext = json!({
            "sender": bob.user(),
            "recipient": alice.user(),
            "keys": { "ed25519": bob.machine.identity_keys().ed25519.to_base64() },
            "recipient_keys": { "ed25519": alice.machine.identity_keys().ed25519.to_base64() },
            "type": CALL_KEY,
            "content": {},
            SIGNATURE: signature,
            PROVEN: true,
        });
        let message = session.encrypt_helper(&plaintext.to_string()).await.unwrap();
        let content = Raw::new(&session.build_encrypted_event(message, None).await.unwrap());
        assert_eq!(alice.read(event(bob.user(), &content.unwrap())).await, None);
    }
}

/// Eve can break X25519, so she has the secret of Bob's Curve25519 key and
/// shows it as her own device's. All her other keys are hers.
async fn eve_with_the_key_of(bob: &Person) -> Person {
    let user = user_id!("@eve:localhost");
    let mut hers = json!(Account::with_device_id(user, device_id!("PHONE")).pickle());
    hers["pickle"]["diffie_hellman_key"] =
        json!(bob.account().await.pickle())["pickle"]["diffie_hellman_key"].clone();
    let account = Account::from_pickle(serde_json::from_value(hers).unwrap()).unwrap();
    let store = Arc::new(MemoryStore::new());
    let devices = DeviceChanges { new: vec![DeviceData::from_account(&account)], ..<_>::default() };
    store.save_pending_changes(PendingChanges { account: Some(account) }).await.unwrap();
    store.save_changes(Changes { devices, ..<_>::default() }).await.unwrap();

    let machine = open(user, &store).await;
    machine.bootstrap_cross_signing(false).await.unwrap();
    let identity = machine.store().private_identity().lock().await.clone();
    let eve = Person { machine, store, identity };
    eve.make_keys().await;
    assert_eq!(eve.machine.identity_keys().curve25519, bob.machine.identity_keys().curve25519);
    assert_ne!(eve.machine.identity_keys().ed25519, bob.machine.identity_keys().ed25519);
    eve
}

/// A session that Eve signed as herself is with her, and not with Bob, whose
/// Curve25519 key it has.
#[async_test]
async fn test_a_session_counts_only_for_whom_it_was_proven() {
    for eve_opens_it in [true, false] {
        let (alice, bob) = both().await;
        let eve = eve_with_the_key_of(&bob).await;
        eve.show_to(&alice, true).await;
        alice.show_to(&eve, true).await;

        if eve_opens_it {
            let hello = eve.write(&alice, CALL_KEY, json!({})).await;
            assert!(alice.read(hello).await.is_some());
        } else {
            let hello = alice.write(&eve, CALL_KEY, json!({})).await;
            assert!(eve.read(hello).await.is_some());
        }
        assert_eq!(alice.proofs_of(&eve).await, [SessionProof::MlDsa]);

        // What she writes over it in Bob's name isn't his.
        let mut session = eve.sessions_with(&alice).await.remove(0);
        let ours = alice.machine.identity_keys().ed25519.to_base64();
        let plaintext = json!({
            "sender": bob.user(),
            "recipient": alice.user(),
            "keys": { "ed25519": bob.machine.identity_keys().ed25519.to_base64() },
            "recipient_keys": { "ed25519": ours },
            "type": CALL_KEY,
            "content": {},
        });
        let message = session.encrypt_helper(&plaintext.to_string()).await.unwrap();
        let content = Raw::new(&session.build_encrypted_event(message, None).await.unwrap());
        assert_eq!(alice.read(event(bob.user(), &content.unwrap())).await, None);

        // And nothing that is for Bob goes over it.
        assert!(alice.open_session_with(&bob).await);
        let message = alice.write(&bob, CALL_KEY, json!({ "for": "Bob" })).await;
        assert!(bob.read(message).await.is_some());

        // The three can go on.
        for (from, to) in [(&eve, &alice), (&alice, &eve), (&bob, &alice), (&alice, &bob)] {
            let message = from.write(to, CALL_KEY, json!({})).await;
            assert!(to.read(message).await.is_some());
        }
    }
}

/// Each first message makes a session, also one that is refused. They stay few,
/// and none of them pushes out the real one.
#[async_test]
async fn test_refused_messages_leave_few_sessions_behind() {
    let (alice, bob) = both().await;
    assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
    let real = alice.sessions_with(&bob).await.remove(0);

    let forger = alice.forger_of(&bob).await;
    for _ in 0..55 {
        let mut session = forger.session(&alice).await;
        let message = forger.write(&mut session, CALL_KEY, json!({}), None).await;
        assert_eq!(alice.read(message).await, None);
    }
    let left = alice.sessions_with(&bob).await;
    assert_eq!(left.len(), 50);
    assert!(left.iter().any(|session| session.session_id() == real.session_id()));
    let key = bob.machine.identity_keys().curve25519.to_base64();
    assert_eq!(alice.store.get_sessions(&key).await.unwrap().unwrap().len(), 50);
}

/// The server shows another identity in Bob's name for a while. What that one
/// wrote stays closed, unless Alice says that it's Bob.
#[async_test]
async fn test_what_another_identity_wrote_waits_for_a_yes() {
    let room = room_id!("!room:localhost");
    for alice_says_yes in [false, true] {
        let (alice, bob) = both().await;
        let store = Arc::new(MemoryStore::new());
        let machine = open_device(bob.user(), device_id!("OTHER"), &store).await;
        machine.bootstrap_cross_signing(false).await.unwrap();
        let identity = machine.store().private_identity().lock().await.clone();
        let other = Person { machine, store, identity };
        other.make_keys().await;

        alice.show_to(&other, true).await;
        other.show_to(&alice, true).await;
        // To-device messages too, except the keys.
        let hello = other.write(&alice, CALL_KEY, json!({})).await;
        assert_eq!(alice.read(hello).await, None);
        let (key, session) = other.share_room_key(&alice).await;
        alice.read(key).await;
        assert!(alice.has_room_key(&session).await);
        let content = json!({ "msgtype": "m.text", "body": "It's me" });
        let content = Raw::new(&content).unwrap().cast_unchecked();
        let encrypted =
            other.machine.encrypt_room_event_raw(room, "m.room.message", &content).await.unwrap();
        let event = json!({
            "sender": bob.user(),
            "event_id": "$one",
            "origin_server_ts": 1,
            "type": "m.room.encrypted",
            "content": encrypted.content,
        });
        let event = Raw::new(&event).unwrap().cast_unchecked();
        let opens =
            async || alice.machine.decrypt_room_event(&event, room, &settings()).await.is_ok();

        assert!(!opens().await);
        if alice_says_yes {
            let shown = alice.machine.get_identity(bob.user(), None).await.unwrap().unwrap();
            shown.other().unwrap().pin_current_master_key().await.unwrap();
            assert!(opens().await);
        } else {
            bob.show_to(&alice, true).await;
            assert!(!opens().await);
            // The real one is who he was.
            assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
        }
    }
}

/// The server shows another device of Bob's with his Curve25519 key. It has no
/// approval, so it isn't taken for the one that writes.
#[async_test]
async fn test_a_made_up_device_with_the_same_key_changes_nothing() {
    let (alice, bob) = both().await;
    for name in ["A", "B", "C", "X", "Y", "Z"] {
        let mut made_up = json!(Account::with_device_id(bob.user(), name.into()).pickle());
        made_up["pickle"]["diffie_hellman_key"] =
            json!(bob.account().await.pickle())["pickle"]["diffie_hellman_key"].clone();
        let made_up = Account::from_pickle(serde_json::from_value(made_up).unwrap()).unwrap();
        let device = DeviceData::try_from(&made_up.device_keys()).unwrap();
        alice.machine.store().save_device_data(&[device]).await.unwrap();
    }
    for _ in 0..2 {
        assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
        assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());
    }
    assert!(alice.proofs_of(&bob).await.contains(&SessionProof::MlDsa));
}

/// Both have a session of their own on the way.
#[async_test]
async fn test_both_sides_open_a_session_at_once() {
    let (alice, bob) = both().await;
    let from_alice = alice.write(&bob, CALL_KEY, json!({})).await;
    let from_bob = bob.write(&alice, CALL_KEY, json!({})).await;
    assert!(alice.read(from_bob).await.is_some());
    assert!(bob.read(from_alice).await.is_some());
    for _ in 0..2 {
        assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
        assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());
    }
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa; 2]);
    assert_eq!(bob.proofs_of(&alice).await, [SessionProof::MlDsa; 2]);
}

/// Does the app ask the server for this person's devices?
async fn asks_for(who: &Person, user: &UserId) -> bool {
    let requests = who.machine.outgoing_requests().await.unwrap();
    requests.iter().any(|request| match request.request() {
        AnyOutgoingRequest::KeysQuery(query) => query.device_keys.contains_key(user),
        _ => false,
    })
}

/// A message is here before the server showed the sender's device. It comes
/// only once, so it waits, also when the app is closed.
#[async_test]
async fn test_a_message_waits_for_the_certificate() {
    require_certificates();
    let (mut alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    let (room_key, session) = bob.share_room_key(&alice).await;
    let call_key = bob.write(&alice, CALL_KEY, json!({ "number": 1 })).await;

    assert!(alice.sync(vec![room_key]).await.is_empty());
    assert!(asks_for(&alice, bob.user()).await);
    alice.restart().await;
    assert!(alice.sync(vec![call_key]).await.is_empty());
    assert!(!alice.has_room_key(&session).await);

    // The device is there and its certificate isn't.
    bob.show_to(&alice, false).await;
    assert!(alice.machine.receive_waiting_messages(&settings()).await.unwrap().is_empty());
    assert!(!alice.has_room_key(&session).await);
    assert!(alice.sessions_with(&bob).await.is_empty());

    bob.show_to(&alice, true).await;
    alice.restart().await;
    let events = alice.machine.receive_waiting_messages(&settings()).await.unwrap();
    let events: Vec<_> = events.into_iter().map(|event| opened(event).unwrap()).collect();
    assert_eq!(events[0]["type"], "m.room_key");
    assert_eq!(
        (&events[1]["type"], &events[1]["content"]["number"]),
        (&CALL_KEY.into(), &1.into())
    );
    assert!(alice.has_room_key(&session).await);
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa]);

    // Each only once.
    assert!(alice.machine.receive_waiting_messages(&settings()).await.unwrap().is_empty());
    assert!(alice.sync(vec![]).await.is_empty());
}

/// What waited is opened before what comes later, and judged in the same way.
#[async_test]
async fn test_a_message_without_a_signature_waits_for_nothing() {
    require_certificates();
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    let forger = alice.forger_of(&bob).await;
    let mut session = forger.session(&alice).await;
    let group = bob.account().await.create_group_session_pair_with_defaults(room_id!("!r:x")).await;
    let room_key = serde_json::to_value(group.0.as_content().await).unwrap();
    let forged = forger.write(&mut session, "m.room_key", room_key, None).await;
    let (room_key, session) = bob.share_room_key(&alice).await;
    assert!(alice.sync(vec![forged, room_key]).await.is_empty());

    bob.show_to(&alice, true).await;
    let later = bob.write(&alice, CALL_KEY, json!({})).await;
    let events: Vec<_> = alice.sync(vec![later]).await.into_iter().map(opened).collect();
    assert_eq!(events.len(), 3);
    assert!(events[0].is_none());
    assert_eq!(events[1].as_ref().unwrap()["type"], "m.room_key");
    assert_eq!(events[2].as_ref().unwrap()["type"], CALL_KEY);
    assert!(alice.has_room_key(&session).await);
    assert_eq!(alice.machine.store().get_inbound_group_sessions().await.unwrap().len(), 1);
}

/// The app is closed after a message was opened, and before it's off the list.
#[async_test]
async fn test_a_message_that_was_opened_twice_does_no_harm() {
    require_certificates();
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    let (room_key, session) = bob.share_room_key(&alice).await;
    assert!(alice.sync(vec![room_key]).await.is_empty());
    let key = "messages-from-unknown-devices";
    let list = alice.machine.store().get_custom_value(key).await.unwrap().unwrap();
    bob.show_to(&alice, true).await;
    assert_eq!(alice.sync(vec![]).await.len(), 1);
    alice.machine.store().set_custom_value(key, list).await.unwrap();
    let events = alice.sync(vec![bob.write(&alice, CALL_KEY, json!({})).await]).await;
    assert_eq!(
        events.into_iter().map(opened).map(|e| e.is_some()).collect::<Vec<_>>(),
        [false, true]
    );
    assert!(alice.has_room_key(&session).await);
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa]);
}

/// The server hands out the first message of a session, enough others for the
/// app to forget that session, and the first one again, all in one answer.
#[async_test]
async fn test_a_message_comes_twice_in_one_answer() {
    let (alice, bob) = both().await;
    let (account, to) = (bob.account().await, bob.device_of(&alice).await);
    let key = account.ml_dsa_65_key().unwrap();
    let signatures = |key: &Raw<_>| {
        let key: Value = key.deserialize_as_unchecked().unwrap();
        key["signatures"][alice.user().as_str()].as_object().unwrap().len()
    };
    let mut events = Vec::new();
    for number in 0..52 {
        let (_, _, keys) = alice.account().await.keys_for_upload();
        let keys = keys.into_iter().filter(|(_, key)| signatures(key) == 2).collect();
        let mut session =
            account.create_outbound_session(&to, &keys, account.device_keys()).unwrap();
        let content = json!({ "number": number });
        let content =
            session.encrypt_and_sign(&to, CALL_KEY, content, None, Some(&key)).await.unwrap();
        events.push(event(bob.user(), &content));
    }
    events.push(events[0].clone());
    let events: Vec<_> = alice.sync(events).await.into_iter().map(opened).collect();
    assert!(events[..52].iter().all(|event| event.is_some()));
    assert_eq!(events[52], None);
}

#[async_test]
async fn test_only_so_many_messages_wait() {
    require_certificates();
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    let mut events = Vec::new();
    for number in 0..120 {
        events.push(bob.write(&alice, CALL_KEY, json!({ "number": number })).await);
    }
    assert!(alice.sync(events).await.is_empty());
    bob.show_to(&alice, true).await;
    let events = alice.machine.receive_waiting_messages(&settings()).await.unwrap();
    assert_eq!(events.len(), 100);
    // She had nothing to do with him, so the first ones wait and no later one takes their place.
    assert_eq!(opened(events[0].clone()).unwrap()["content"]["number"], 0);
}

/// Alice and Bob with older apps, and a session in each direction.
async fn from_before() -> (Person, Person) {
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, false).await;
    bob.show_to(&alice, false).await;
    for (from, to) in [(&alice, &bob), (&bob, &alice)] {
        assert!(to.read(from.write(to, CALL_KEY, json!({})).await).await.is_some());
    }
    (alice, bob)
}

/// One still has the older app. All goes on as before.
#[async_test]
async fn test_an_older_app_goes_on_as_before() {
    let (alice, bob) = from_before().await;
    require_certificates();
    // Only Alice has the new app, and Bob's doesn't look at certificates.
    alice.show_to(&bob, false).await;
    bob.show_to(&alice, false).await;

    let old = bob.sessions_with(&alice).await.remove(0);
    let to = bob.device_of(&alice).await;
    let content = old.clone().encrypt(&to, CALL_KEY, json!({}), None).await.unwrap();
    assert!(alice.read(event(bob.user(), &content)).await.is_some());
    assert!(!alice.open_session_with(&bob).await);
    assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());

    // Also over a session that his app opens now.
    let forger = alice.forger_of(&bob).await;
    let mut session = forger.session(&alice).await;
    let message = forger.write(&mut session, CALL_KEY, json!({}), None).await;
    assert!(alice.read(message).await.is_some());
    assert!(alice.proofs_of(&bob).await.iter().all(|proof| *proof == SessionProof::Classical));
}

/// Both update. What was on its way still arrives, and nothing new goes over
/// the older sessions.
#[async_test]
async fn test_sessions_from_before_are_replaced() {
    let (alice, bob) = from_before().await;
    let mut old = bob.sessions_with(&alice).await.remove(0);
    let to_alice = bob.device_of(&alice).await;
    let group = bob.account().await.create_group_session_pair_with_defaults(room_id!("!r:x")).await;
    let room_key = serde_json::to_value(group.0.as_content().await).unwrap();
    let mut on_its_way = async |kind: &str, content: &Value| {
        event(bob.user(), &old.encrypt(&to_alice, kind, content, None).await.unwrap())
    };

    require_certificates();
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;

    // Bob sent this before he updated.
    assert!(alice.read(on_its_way("m.room_key", &room_key).await).await.is_some());
    assert_eq!(alice.read(on_its_way(CALL_KEY, &json!({})).await).await, None);
    assert_eq!(alice.read(on_its_way("m.secret.send", &json!({})).await).await, None);
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::Classical]);

    let new = bob.write(&alice, CALL_KEY, json!({})).await;
    assert!(alice.look_into(&bob, &new).await[SIGNATURE].is_string());
    assert!(alice.read(new).await.is_some());
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::Missing, SessionProof::MlDsa]);
    assert_eq!(alice.read(on_its_way("m.room_key", &room_key).await).await, None);
    assert!(!alice.open_session_with(&bob).await);
    assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());
}

/// If nothing signed ever comes, the older sessions end by themselves.
#[async_test]
async fn test_sessions_from_before_end_after_a_day() {
    let (alice, bob) = from_before().await;
    let mut old = bob.sessions_with(&alice).await.remove(0);
    let to_alice = bob.device_of(&alice).await;
    require_certificates();
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;

    // Or this device's clock was a year ahead when it learned about the signatures.
    for (hours, arrives) in [(23, true), (25, false), (-365 * 24, false)] {
        let mut device = alice.device_of(&bob).await;
        let time = std::time::Duration::from_secs(i64::unsigned_abs(hours) * 60 * 60);
        let now = std::time::SystemTime::now();
        let since = if hours > 0 { now - time } else { now + time };
        device.set_signs_since(ruma::MilliSecondsSinceUnixEpoch::from_system_time(since).unwrap());
        alice.machine.store().save_device_data(&[device]).await.unwrap();

        let room = room_id!("!room:localhost");
        let group = bob.account().await.create_group_session_pair_with_defaults(room).await;
        let room_key = serde_json::to_value(group.0.as_content().await).unwrap();
        let content = old.encrypt(&to_alice, "m.room_key", &room_key, None).await.unwrap();
        assert_eq!(alice.read(event(bob.user(), &content)).await.is_some(), arrives);
        assert_eq!(alice.has_room_key(group.0.session_id()).await, arrives);
    }
}

/// Bob's app is new, and he doesn't know yet that Alice's is too. He goes on
/// with the session from before and signs that one.
#[async_test]
async fn test_a_session_from_before_can_be_signed() {
    let (alice, bob) = from_before().await;
    require_certificates();
    bob.show_to(&alice, true).await;
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::Classical]);
    assert!(!bob.open_session_with(&alice).await);
    let message = bob.write(&alice, CALL_KEY, json!({})).await;
    let inside = alice.look_into(&bob, &message).await;
    assert!(inside[SIGNATURE].is_string() && inside.get(PROVEN).is_none());
    assert!(alice.read(message).await.is_some());
    assert_eq!(alice.proofs_of(&bob).await, [SessionProof::MlDsa]);

    // Then he learns it. Alice signs too, as nothing proved her.
    alice.show_to(&bob, true).await;
    let message = alice.write(&bob, CALL_KEY, json!({})).await;
    assert!(bob.look_into(&alice, &message).await[SIGNATURE].is_string());
    assert!(bob.read(message).await.is_some());
    assert_eq!(bob.proofs_of(&alice).await, [SessionProof::MlDsa]);
}

/// What an older app stored has no word about signatures.
#[async_test]
async fn test_stored_sessions_are_from_before() {
    let (alice, bob) = both().await;
    assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
    let session = alice.sessions_with(&bob).await.remove(0);
    let mut stored = json!(session.pickle().await);
    stored.as_object_mut().unwrap().remove("trust").unwrap();
    let keys = alice.account().await.device_keys();
    let session = Session::from_pickle(keys, serde_json::from_value(stored).unwrap()).unwrap();
    assert_eq!(session.proof(), SessionProof::Classical);
}

/// The server takes 4 MB at once, and each first message has a signature.
#[async_test]
async fn test_a_request_holds_at_most_100_messages() {
    let alice = Person::new(alice()).await;
    let bob = Person::new(bob()).await;
    let public = bob.identity.to_public_identity().await.unwrap();
    let mut devices = serde_json::Map::new();
    let mut claimed = BTreeMap::new();
    for number in 0..101 {
        let name = format!("DEVICE{number}");
        let mut account = Account::with_device_id(bob.user(), name.as_str().into());
        account.generate_fallback_key_if_needed();
        let mut keys = account.device_keys();
        bob.identity.sign_device_keys(&mut keys).await.unwrap();
        devices.insert(name.clone(), json!(keys));
        let mut keys = account.signed_fallback_keys();
        keys.retain(|id, _| id.algorithm().as_str() == HYBRID_ONE_TIME_KEY_ALGORITHM);
        claimed.insert(name.as_str().into(), keys);
    }
    let response =
        ruma_response_from_json::<ruma::api::client::keys::get_keys::v3::Response>(&json!({
            "device_keys": { bob.user(): devices },
            "master_keys": { bob.user(): public.master_key() },
            "self_signing_keys": { bob.user(): public.self_signing_key() },
        }));
    alice.machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
    let users = [bob.user()];
    let (id, _) = alice.machine.get_missing_sessions(users.into_iter()).await.unwrap().unwrap();
    let response = ClaimResponse::new(BTreeMap::from([(bob.user().to_owned(), claimed)]));
    alice.machine.mark_request_as_sent(&id, &response).await.unwrap();

    let settings = assign!(EncryptionSettings::default(), {
        sharing_strategy: CollectStrategy::IdentityBasedStrategy,
    });
    let room = room_id!("!room:localhost");
    let requests = alice.machine.share_room_key(room, users.into_iter(), settings).await.unwrap();
    let mut counts: Vec<_> = requests.iter().map(|request| request.message_count()).collect();
    counts.sort();
    assert_eq!(counts, [1, 100]);
    let size = requests.iter().map(|r| json!(r.messages).to_string().len()).max().unwrap();
    assert!((1_000_000..2_000_000).contains(&size), "{size}");
}

#[async_test]
async fn test_a_signed_session_goes_on_after_a_day() {
    let (alice, bob) = from_before().await;
    require_certificates();
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;

    for (hours, kind) in [(23, CALL_KEY), (25, CALL_KEY), (25, "m.dummy"), (24 * 90, CALL_KEY)] {
        let mut device = alice.device_of(&bob).await;
        let since = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 60 * 60);
        device.set_signs_since(ruma::MilliSecondsSinceUnixEpoch::from_system_time(since).unwrap());
        alice.machine.store().save_device_data(&[device]).await.unwrap();

        let read = alice.read(bob.write(&alice, kind, json!({})).await).await;
        assert!(read.is_some(), "{kind} after {hours} hours");
    }
}

/// Alice's app was put back from a copy. What Bob sends still arrives, and Alice
/// writes over a new session, so that Bob can open it.
#[async_test]
async fn test_a_store_from_a_copy_sends_over_new_sessions() {
    let (alice, bob) = from_before().await;
    require_certificates();
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;
    alice.open_session_with(&bob).await;
    assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());
    assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
    let before = alice.sessions_with(&bob).await.len();
    assert!(!alice.open_session_with(&bob).await);

    alice.machine.update_tracked_users([bob.user()]).await.unwrap();
    alice.machine.send_over_new_sessions().await.unwrap();
    assert!(alice.read(bob.write(&alice, CALL_KEY, json!({})).await).await.is_some());
    assert!(alice.open_session_with(&bob).await);
    assert_eq!(alice.sessions_with(&bob).await.len(), before + 1);
    assert!(!alice.open_session_with(&bob).await);
    assert!(bob.read(alice.write(&bob, CALL_KEY, json!({})).await).await.is_some());
}

/// The server gives out Bob's fallback key once more, and keeps the first
/// message that Alice sent with it. Bob forgets the session after many others,
/// and still has that key.
#[async_test]
async fn test_a_first_message_opens_only_once() {
    let (alice, bob) = both().await;
    let (id, request) =
        alice.machine.get_missing_sessions([bob.user()].into_iter()).await.unwrap().unwrap();
    let algorithm = &request.one_time_keys[bob.user()][bob.machine.device_id()];
    let (_, _, fallback_keys) = bob.account().await.keys_for_upload();
    let key = fallback_keys.into_iter().find(|(id, _)| id.algorithm() == *algorithm).unwrap();
    let keys = BTreeMap::from([(bob.machine.device_id().to_owned(), BTreeMap::from([key]))]);
    let response = ClaimResponse::new(BTreeMap::from([(bob.user().to_owned(), keys)]));
    alice.machine.mark_request_as_sent(&id, &response).await.unwrap();

    let message = alice.write(&bob, CALL_KEY, json!({ "number": 1 })).await;
    assert!(bob.read(message.clone()).await.is_some());
    let forgotten_sessions = bob.sessions_with(&alice).await;
    assert_eq!(forgotten_sessions.len(), 1);
    let key = alice.machine.identity_keys().curve25519.to_base64();
    bob.machine.store().get_sessions(&key).await.unwrap().unwrap().lock().await.clear();
    let changes = Changes { forgotten_sessions, ..Default::default() };
    bob.machine.store().save_changes(changes).await.unwrap();
    assert!(bob.sessions_with(&alice).await.is_empty());
    assert!(bob.read(message).await.is_none());
}
