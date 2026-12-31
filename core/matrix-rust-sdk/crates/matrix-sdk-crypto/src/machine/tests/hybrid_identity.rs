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

//! Tests for what counts as an approved device once there are certificates.

use std::sync::Arc;

use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, DeviceKeyAlgorithm, DeviceKeyId, TransactionId, UserId,
    api::client::keys::get_keys::v3::Response, canonical_json::to_canonical_value, device_id,
    user_id,
};
use serde_json::{Value, json};
use vodozemac::Ed25519SecretKey;

use crate::{
    Account, DeviceData, OlmMachine, OlmMachineBuilder, OtherUserIdentity, OtherUserIdentityData,
    identities::certificate::{
        CertificateState, HybridSigner, certify, testing::require_certificates,
    },
    olm::PrivateCrossSigningIdentity,
    store::MemoryStore,
    types::{DeviceKeys, requests::AnyOutgoingRequest},
};

fn alice() -> &'static UserId {
    user_id!("@alice:localhost")
}

fn bob() -> &'static UserId {
    user_id!("@bob:localhost")
}

/// Someone as the server shows them.
struct Person {
    identity: PrivateCrossSigningIdentity,
    devices: Vec<DeviceKeys>,
}

impl Person {
    fn new(user: &UserId) -> Self {
        Self { identity: PrivateCrossSigningIdentity::new(user.to_owned()), devices: vec![] }
    }

    async fn with(mut self, name: &DeviceId, certificate: bool) -> Self {
        self.add(name, certificate).await;
        self
    }

    async fn add(&mut self, name: &DeviceId, certificate: bool) -> Account {
        let account = Account::with_device_id(self.identity.user_id(), name);
        let mut keys = account.device_keys();
        self.identity.sign_device_keys(&mut keys).await.unwrap();
        if certificate {
            let key = account.ml_dsa_65_key().unwrap();
            self.identity.certify_device(&mut keys, &key).await.unwrap();
        }
        self.devices.retain(|device| device.device_id != name);
        self.devices.push(keys);
        account
    }

    /// The server no longer shows this device's certificate.
    fn strip(&mut self, name: &DeviceId) {
        let device = self.devices.iter_mut().find(|device| device.device_id == name).unwrap();
        *device = device.clone().without_certificate();
    }

    /// A device made by someone who has the Ed25519 keys and not the seeds.
    async fn forge(&mut self, name: &DeviceId, forger: &Ed25519SecretKey) {
        let account = self.add(name, false).await;
        let keys = self.devices.last_mut().unwrap();
        let [master, self_signing] = [
            self.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
            self.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed(),
        ]
        .map(|seed| Ed25519SecretKey::from_base64(&seed).unwrap());
        certify(
            keys,
            &account.ml_dsa_65_key().unwrap(),
            &HybridSigner::with_other_key(&master, forger),
            &HybridSigner::with_other_key(&self_signing, forger),
        )
        .unwrap();
    }

    async fn show_to(&self, machine: &OlmMachine) {
        self.answer(machine, &TransactionId::new()).await;
    }

    async fn answer(&self, machine: &OlmMachine, request: &TransactionId) {
        let user = self.identity.user_id();
        let public = self.identity.to_public_identity().await.unwrap();
        let devices: serde_json::Map<String, Value> = self
            .devices
            .iter()
            .map(|device| (device.device_id.to_string(), json!(device)))
            .collect();
        let response: Response = ruma_response_from_json(&json!({
            "device_keys": { user: devices },
            "master_keys": { user: public.master_key() },
            "self_signing_keys": { user: public.self_signing_key() },
            "user_signing_keys": { user: public.user_signing_key() },
        }));
        machine.mark_request_as_sent(request, &response).await.unwrap();
    }
}

async fn machine() -> OlmMachine {
    OlmMachine::new(alice(), device_id!("ALICE")).await
}

/// Would this device get anything that is secret?
async fn approved(machine: &OlmMachine, name: &DeviceId) -> bool {
    let device = machine.get_device(bob(), name, None).await.unwrap().unwrap();
    device.is_cross_signed_by_owner()
}

/// What do Bob's certificates mean for writing to him?
async fn state(machine: &OlmMachine) -> CertificateState {
    machine.get_user_devices(bob(), None).await.unwrap().certificates()
}

async fn identity(machine: &OlmMachine) -> OtherUserIdentity {
    machine.get_identity(bob(), None).await.unwrap().unwrap().other().unwrap()
}

/// Bob, whom Alice's app knows from the time before certificates.
async fn known_bob(machine: &OlmMachine) -> Person {
    let bob = Person::new(bob()).with(device_id!("PHONE"), false).await;
    bob.show_to(machine).await;
    require_certificates();
    assert!(approved(machine, device_id!("PHONE")).await);
    bob
}

#[async_test]
async fn test_a_new_contact_needs_a_certificate() {
    require_certificates();
    let machine = machine().await;
    let mut bob = Person::new(bob()).with(device_id!("PHONE"), false).await;
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("PHONE")).await);
    assert_eq!(state(&machine).await, CertificateState::Missing);

    // As soon as it's there all is well.
    let account = bob.add(device_id!("LAPTOP"), true).await;
    bob.show_to(&machine).await;
    assert!(approved(&machine, device_id!("LAPTOP")).await);
    assert!(!approved(&machine, device_id!("PHONE")).await);
    assert_eq!(state(&machine).await, CertificateState::Valid);
    assert!(!identity(&machine).await.identity_needs_user_approval());
    let device = machine.get_device(self::bob(), device_id!("LAPTOP"), None).await.unwrap();
    assert_eq!(
        &device.unwrap().hybrid().unwrap().ml_dsa_key,
        account.ml_dsa_65_key().unwrap().public_key()
    );
}

#[async_test]
async fn test_a_known_contact_changes_over() {
    let machine = machine().await;
    let mut bob = known_bob(&machine).await;

    // Still an old app, also on a new device.
    bob.add(device_id!("TABLET"), false).await;
    bob.show_to(&machine).await;
    assert!(approved(&machine, device_id!("TABLET")).await);
    assert_eq!(state(&machine).await, CertificateState::NotYet);

    // The first certificate changes what counts for new devices, not for the ones we know.
    bob.add(device_id!("LAPTOP"), true).await;
    bob.add(device_id!("OLD"), false).await;
    bob.show_to(&machine).await;
    for (name, expected) in [("PHONE", true), ("TABLET", true), ("LAPTOP", true), ("OLD", true)] {
        assert_eq!(approved(&machine, name.into()).await, expected, "{name}");
    }
    bob.add(device_id!("NEW"), false).await;
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("NEW")).await);
    assert!(approved(&machine, device_id!("PHONE")).await);
    assert!(!identity(&machine).await.identity_needs_user_approval());
}

/// Once checked, a certificate stays good for the same keys. So a server that
/// throws certificates away changes nothing.
#[async_test]
async fn test_a_certificate_can_not_be_taken_away() {
    require_certificates();
    let machine = machine().await;
    let mut bob = Person::new(bob()).with(device_id!("PHONE"), true).await;
    bob.show_to(&machine).await;
    bob.strip(device_id!("PHONE"));
    bob.show_to(&machine).await;
    assert!(approved(&machine, device_id!("PHONE")).await);

    bob.add(device_id!("LAPTOP"), true).await;
    bob.strip(device_id!("LAPTOP"));
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("LAPTOP")).await);
    assert_eq!(state(&machine).await, CertificateState::Valid);

    // Without the ones that we have checked there's nobody to write to.
    bob.devices.retain(|device| device.device_id == "LAPTOP");
    bob.show_to(&machine).await;
    assert_eq!(state(&machine).await, CertificateState::Gone);
    bob.devices.clear();
    bob.show_to(&machine).await;
    assert_eq!(state(&machine).await, CertificateState::NoDevice);
}

/// The device says something else of itself, with Ed25519 signatures that are
/// right. The certificate wasn't for that.
#[async_test]
async fn test_a_certificate_is_for_what_the_device_said() {
    require_certificates();
    let machine = machine().await;
    let mut bob = Person::new(bob());
    let account = bob.add(device_id!("PHONE"), true).await;
    bob.show_to(&machine).await;
    assert!(approved(&machine, device_id!("PHONE")).await);

    let mut keys = account.unsigned_device_keys();
    keys.algorithms.push("m.made.up".into());
    let signature = account.sign_json(to_canonical_value(&keys).unwrap()).unwrap();
    keys.signatures.add_signature(
        self::bob().to_owned(),
        DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device_id!("PHONE")),
        signature,
    );
    bob.identity.sign_device_keys(&mut keys).await.unwrap();
    bob.devices = vec![keys];
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("PHONE")).await);
}

#[async_test]
async fn test_ed25519_alone_adds_no_device() {
    let forger = Ed25519SecretKey::new();
    let machine = machine().await;
    let mut bob = known_bob(&machine).await;
    bob.add(device_id!("PHONE2"), true).await;
    bob.show_to(&machine).await;

    // Next to the real ones, without a certificate and with a false one.
    bob.add(device_id!("FALSE1"), false).await;
    bob.forge(device_id!("FALSE2"), &forger).await;
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("FALSE1")).await);
    assert!(!approved(&machine, device_id!("FALSE2")).await);
    assert!(approved(&machine, device_id!("PHONE2")).await);
    assert!(!identity(&machine).await.identity_needs_user_approval());

    // In place of the real ones: that's another identity, although its Ed25519 keys are the same.
    let before = identity(&machine).await.name().unwrap();
    bob.devices.retain(|device| device.device_id == "FALSE2");
    bob.show_to(&machine).await;
    let changed = identity(&machine).await;
    assert!(changed.identity_needs_user_approval());
    let after = changed.name().unwrap();
    assert_ne!(before, after);

    // Whoever accepts it has seen just this one.
    assert!(!changed.pin_if_shown(&before, true).await.unwrap());
    assert!(identity(&machine).await.identity_needs_user_approval());
    assert!(changed.pin_if_shown(&after, true).await.unwrap());
    assert!(!identity(&machine).await.identity_needs_user_approval());
    assert!(approved(&machine, device_id!("FALSE2")).await);
}

#[async_test]
async fn test_a_new_identity_has_to_be_accepted_and_needs_a_certificate() {
    require_certificates();
    let machine = machine().await;
    Person::new(bob()).with(device_id!("PHONE"), true).await.show_to(&machine).await;

    let mut second = Person::new(bob()).with(device_id!("PHONE2"), false).await;
    second.show_to(&machine).await;
    let changed = identity(&machine).await;
    assert!(changed.identity_needs_user_approval());
    let master_key = changed.master_key().get_first_key().unwrap().to_base64();
    assert_eq!(changed.name(), Some(master_key.clone()));
    assert!(changed.pin_if_shown(&master_key, true).await.unwrap());
    assert!(!identity(&machine).await.identity_needs_user_approval());
    assert!(!approved(&machine, device_id!("PHONE2")).await);

    second.add(device_id!("PHONE2"), true).await;
    second.add(device_id!("PHONE3"), true).await;
    second.show_to(&machine).await;
    assert!(approved(&machine, device_id!("PHONE3")).await);
    assert!(!identity(&machine).await.identity_needs_user_approval());
}

/// The signature that marks someone as checked is on the Ed25519 key alone.
#[async_test]
async fn test_a_checked_contact_is_no_longer_checked_with_other_ml_dsa_keys() {
    require_certificates();
    let machine = machine().await;
    machine.bootstrap_cross_signing(false).await.unwrap();
    let own = machine.store().private_identity().lock().await.clone();
    let mut bob = Person::new(bob()).with(device_id!("PHONE"), true).await;
    bob.show_to(&machine).await;
    identity(&machine).await.verify().await.unwrap();

    // The server shows Alice's signature on Bob's master key.
    let data = OtherUserIdentityData::from_private(&bob.identity).await;
    let signed = own.user_signing_key.lock().await.as_ref().unwrap().sign_user(&data).unwrap();
    bob.identity.master_key.lock().await.as_mut().unwrap().public_key_mut().as_mut().signatures =
        signed.signatures;
    bob.show_to(&machine).await;
    assert!(identity(&machine).await.is_verified());

    bob.devices.clear();
    bob.forge(device_id!("FALSE"), &Ed25519SecretKey::new()).await;
    bob.show_to(&machine).await;
    let changed = identity(&machine).await;
    assert!(!changed.is_verified() && changed.identity_needs_user_approval());
    assert!(changed.has_verification_violation());
}

/// We know our own fingerprint, whatever our certificates say.
#[async_test]
async fn test_own_devices_need_a_certificate_for_our_own_keys() {
    require_certificates();
    let machine = machine().await;
    machine.bootstrap_cross_signing(false).await.unwrap();
    let mut own = Person::new(alice());
    own.identity = machine.store().private_identity().lock().await.clone();
    own.forge(device_id!("FALSE"), &Ed25519SecretKey::new()).await;
    own.show_to(&machine).await;
    let approved = async |name: &DeviceId| {
        let device = machine.get_device(alice(), name, None).await.unwrap().unwrap();
        (device.is_cross_signed_by_owner(), device.is_verified())
    };
    assert_eq!(approved(device_id!("FALSE")).await, (false, false));

    own.add(device_id!("LAPTOP"), true).await;
    own.add(device_id!("OLD"), false).await;
    let mut this = machine.store().get_own_device().await.unwrap().as_device_keys().clone();
    own.identity.sign_device_keys(&mut this).await.unwrap();
    own.devices.push(this);
    own.show_to(&machine).await;
    assert_eq!(approved(device_id!("FALSE")).await, (false, false));
    assert_eq!(approved(device_id!("LAPTOP")).await, (true, true));
    assert_eq!(approved(device_id!("OLD")).await, (false, false));
    // This device itself doesn't wait for the server to show its certificate.
    assert_eq!(approved(device_id!("ALICE")).await, (true, true));
}

/// Whoever breaks Ed25519 puts another user-signing key under our master key, or
/// this device never got the private master key. It doesn't take a certificate of
/// other ML-DSA keys for ours because of that.
#[async_test]
async fn test_our_own_ml_dsa_key_stays_the_one_we_know() {
    require_certificates();
    let own_identity = async |machine: &OlmMachine| {
        machine.get_identity(alice(), None).await.unwrap().unwrap().own().unwrap()
    };
    for has_master_key in [true, false] {
        let machine = machine().await;
        machine.bootstrap_cross_signing(false).await.unwrap();
        let ours = machine.store().private_identity().lock().await.clone();
        let mut own = Person::new(alice());
        // Another user-signing key, with the right signature of the master key.
        own.identity = PrivateCrossSigningIdentity::from_pickle(ours.pickle().await).unwrap();
        let another = Person::new(alice()).identity;
        let another = another.user_signing_key.lock().await.take();
        *own.identity.user_signing_key.lock().await = another;
        if !has_master_key {
            own.identity = PrivateCrossSigningIdentity::from_pickle(ours.pickle().await).unwrap();
            *ours.master_key.lock().await = None;
        }

        own.forge(device_id!("FALSE"), &Ed25519SecretKey::new()).await;
        own.show_to(&machine).await;
        let device = machine.get_device(alice(), device_id!("FALSE"), None).await.unwrap().unwrap();
        assert!(!device.is_cross_signed_by_owner() && !device.is_verified());
        // With the master key we know better than what the server shows.
        assert_eq!(own_identity(&machine).await.is_verified(), has_master_key);

        // The real ones go on as before.
        own.devices.clear();
        own.add(device_id!("LAPTOP"), true).await;
        own.show_to(&machine).await;
        let device =
            machine.get_device(alice(), device_id!("LAPTOP"), None).await.unwrap().unwrap();
        assert!(device.is_cross_signed_by_owner() && device.is_verified());
        assert!(own_identity(&machine).await.is_verified());
    }
}

/// A device from before the certificates counts without one only until it shows
/// its first. After that nobody makes it say something else with Ed25519 alone.
#[async_test]
async fn test_a_known_device_does_not_go_back() {
    let machine = machine().await;
    let mut bob = Person::new(bob());
    let account = bob.add(device_id!("PHONE"), false).await;
    bob.show_to(&machine).await;
    require_certificates();
    let mut keys = bob.devices[0].clone();
    let key = account.ml_dsa_65_key().unwrap();
    bob.identity.certify_device(&mut keys, &key).await.unwrap();
    bob.devices = vec![keys];
    bob.show_to(&machine).await;
    assert!(approved(&machine, device_id!("PHONE")).await);

    let mut keys = account.unsigned_device_keys();
    keys.algorithms.push("m.made.up".into());
    let signature = account.sign_json(to_canonical_value(&keys).unwrap()).unwrap();
    keys.signatures.add_signature(
        self::bob().to_owned(),
        DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device_id!("PHONE")),
        signature,
    );
    bob.identity.sign_device_keys(&mut keys).await.unwrap();
    bob.devices = vec![keys];
    bob.show_to(&machine).await;
    assert!(!approved(&machine, device_id!("PHONE")).await);
}

/// The app that kept no certificates knew people already. It asks once for all
/// of them.
#[async_test]
async fn test_certificates_of_known_people_are_asked_for_once() {
    let store = Arc::new(MemoryStore::new());
    let open = async || {
        OlmMachineBuilder::new(alice(), device_id!("ALICE"))
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap()
    };
    let old = open().await;
    old.update_tracked_users([bob()]).await.unwrap();
    let mut someone = Person::new(bob()).with(device_id!("PHONE"), true).await;
    someone.strip(device_id!("PHONE"));
    let asks = async |machine: &OlmMachine| {
        let requests = machine.outgoing_requests().await.unwrap();
        let query = requests.iter().find_map(|request| match request.request() {
            AnyOutgoingRequest::KeysQuery(query) => Some((request.request_id(), query)),
            _ => None,
        });
        let query = query.filter(|(_, query)| query.device_keys.contains_key(bob()));
        query.map(|(id, _)| id.to_owned())
    };
    let request = asks(&old).await.unwrap();
    someone.answer(&old, &request).await;
    assert!(asks(&old).await.is_none());

    require_certificates();
    let new = open().await;
    let request = asks(&new).await.unwrap();
    someone.answer(&new, &request).await;
    assert!(asks(&open().await).await.is_none());
}

/// What an older app stored has no word about certificates.
#[async_test]
async fn test_stored_people_and_devices_are_known_from_before() {
    require_certificates();
    let bob = Person::new(bob()).with(device_id!("PHONE"), false).await;
    let new_device = DeviceData::try_from(&bob.devices[0]).unwrap();
    let new_identity = OtherUserIdentityData::from_private(&bob.identity).await;
    assert!(!new_identity.is_device_signed(&new_device));

    let mut device = json!(new_device);
    device.as_object_mut().unwrap().remove("known_before").unwrap();
    device.as_object_mut().unwrap().remove("hybrid").unwrap();
    let mut identity = json!(new_identity);
    identity.as_object_mut().unwrap().remove("hybrid").unwrap();
    let old_device: DeviceData = serde_json::from_value(device).unwrap();
    let old_identity: OtherUserIdentityData = serde_json::from_value(identity).unwrap();
    assert!(old_identity.is_device_signed(&old_device));
    assert!(!old_identity.is_device_signed(&new_device));

    // And what is stored now comes back as it was.
    let again: DeviceData = serde_json::from_value(json!(new_device)).unwrap();
    assert!(!old_identity.is_device_signed(&again));
}
