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

//! Tests for one-time keys that a device signs with ML-DSA too.

use std::{collections::BTreeMap, iter};

use matrix_sdk_test::async_test;
use assert_matches::assert_matches;
use ruma::{
    OneTimeKeyAlgorithm, OwnedOneTimeKeyId, OwnedTransactionId, api::client::keys::claim_keys, device_id,
    serde::Raw, user_id,
};
use serde_json::{Value, json};
use vodozemac::{Ed25519SecretKey, MlDsaRole, olm::OlmMessage};

use crate::{
    Account, DeviceData, OlmMachine,
    error::SessionCreationError,
    identities::certificate::{
        HybridDevice, HybridSigner, NotHybrid, certify_first_version, check,
    },
    olm::PrivateCrossSigningIdentity,
    types::{
        DeviceKeys, HYBRID_ONE_TIME_KEY_ALGORITHM, OneTimeKey,
        SIGNED_HYBRID_ONE_TIME_KEY_ALGORITHM, one_time_key_algorithm,
    },
};

const ML_DSA: &str = "io.github.orion2809.ml_dsa_65:PHONE";

type Keys = BTreeMap<OwnedOneTimeKeyId, Raw<ruma::encryption::OneTimeKey>>;

const BOB: &str = "@bob:localhost";

struct Bob {
    account: Account,
    identity: PrivateCrossSigningIdentity,
}

impl Bob {
    fn new() -> Self {
        let mut account = Account::with_device_id(user_id!("@bob:localhost"), device_id!("PHONE"));
        account.update_key_counts(&BTreeMap::new(), Some(&[]), true);
        let identity = PrivateCrossSigningIdentity::new(account.user_id().to_owned());
        Self { account, identity }
    }

    async fn keys(&self, first_version: bool) -> DeviceKeys {
        let mut keys = self.account.device_keys();
        self.identity.sign_device_keys(&mut keys).await.unwrap();
        let key = self.account.ml_dsa_65_key().unwrap();
        if first_version {
            let [master, self_signing] = [
                self.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
                self.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed(),
            ]
            .map(|seed| Ed25519SecretKey::from_base64(&seed).unwrap());
            certify_first_version(
                &mut keys,
                &key,
                &HybridSigner::new(&master, MlDsaRole::Master),
                &HybridSigner::new(&self_signing, MlDsaRole::SelfSigning),
            )
            .unwrap();
        } else {
            self.identity.certify_device(&mut keys, &key).await.unwrap();
        }
        keys
    }

    async fn certificate(&self, first_version: bool) -> Result<HybridDevice, NotHybrid> {
        let identity = self.identity.to_public_identity().await.unwrap();
        let keys = self.keys(first_version).await;
        check(&keys, identity.master_key(), identity.self_signing_key())
    }

    /// Bob's device as Alice's app stores it.
    async fn device(&self) -> DeviceData {
        let mut device = DeviceData::try_from(&self.account.device_keys()).unwrap();
        assert!(device.set_hybrid(Some(self.certificate(false).await.unwrap())));
        device
    }

    /// What the server gives to someone who asks for one key.
    fn claim(&self, algorithm: &OneTimeKeyAlgorithm, fallback: bool) -> Keys {
        let (_, one_time_keys, fallback_keys) = self.account.keys_for_upload();
        let keys = if fallback { fallback_keys } else { one_time_keys };
        keys.into_iter().filter(|(id, _)| id.algorithm() == *algorithm).take(1).collect()
    }
}

fn change(keys: &Keys, change: impl Fn(&mut Value)) -> Keys {
    keys.iter()
        .map(|(id, key)| {
            let mut key: Value = key.deserialize_as_unchecked().unwrap();
            change(&mut key);
            (id.clone(), Raw::new(&key).unwrap().cast_unchecked())
        })
        .collect()
}

fn alice() -> Account {
    Account::with_device_id(user_id!("@alice:localhost"), device_id!("ALICE"))
}

fn is_refused(device: &DeviceData, keys: &Keys) -> bool {
    let alice = alice();
    match alice.create_outbound_session(device, keys, alice.device_keys()) {
        Ok(_) => false,
        Err(SessionCreationError::InvalidSignature { .. }) => true,
        Err(error) => panic!("{error}"),
    }
}

#[async_test]
async fn test_a_key_needs_both_signatures() {
    let bob = Bob::new();
    let device = bob.device().await;
    let algorithm = device.one_time_key_algorithm();
    assert_eq!(algorithm.as_str(), SIGNED_HYBRID_ONE_TIME_KEY_ALGORITHM);

    for fallback in [false, true] {
        let keys = bob.claim(&algorithm, fallback);
        assert!(!is_refused(&device, &keys));

        // Without the second signature, without the first, or with one that isn't right.
        let without = |name: &str| {
            change(&keys, |key| {
                key["signatures"][BOB].as_object_mut().unwrap().remove(name).unwrap();
            })
        };
        assert!(is_refused(&device, &without(ML_DSA)));
        assert!(is_refused(&device, &without("ed25519:PHONE")));
        for bad in [json!("AAAA"), json!(""), json!("A".repeat(4412))] {
            let keys = change(&keys, |key| key["signatures"][BOB][ML_DSA] = bad.clone());
            assert!(is_refused(&device, &keys), "{bad}");
        }
    }

    // The server has keys with one signature. They don't count under any name.
    let old = bob.claim(&HYBRID_ONE_TIME_KEY_ALGORITHM.into(), true);
    assert_eq!(old.len(), 1);
    assert!(is_refused(&device, &old));
}

/// Someone has the device's Ed25519 key, and makes keys of their own.
#[async_test]
async fn test_a_key_signed_by_another_ml_dsa_key_is_refused() {
    let bob = Bob::new();
    let device = bob.device().await;
    let algorithm = device.one_time_key_algorithm();
    let mut forged = bob.claim(&algorithm, false);

    // The right device with the wrong ML-DSA key.
    let other = Account::with_device_id(user_id!("@bob:localhost"), device_id!("PHONE"));
    for raw in forged.values_mut() {
        let OneTimeKey::SignedKey(mut key) =
            OneTimeKey::deserialize(algorithm.clone(), raw).unwrap();
        key.sign_with_ml_dsa(&bob.account.device_keys(), &other.ml_dsa_65_key().unwrap()).unwrap();
        *raw = key.into_raw();
    }
    assert!(is_refused(&device, &forged));

    // A signature that was made for another of the device's keys.
    let (_, keys, _) = bob.account.keys_for_upload();
    let signatures: Vec<Value> = keys
        .values()
        .take(2)
        .map(|key| key.deserialize_as_unchecked::<Value>().unwrap()["signatures"].clone())
        .collect();
    let first: Keys = keys.into_iter().take(1).collect();
    assert!(!is_refused(&device, &first));
    let swapped = change(&first, |key| {
        key["signatures"][BOB][ML_DSA] = signatures[1][BOB][ML_DSA].clone();
    });
    assert!(is_refused(&device, &swapped));
}

/// A device that has no certificate has old keys only. One of the first version
/// is none: a server that kept it could show the device without its later
/// promises, once it had hidden it for a moment.
#[async_test]
async fn test_older_devices_get_sessions_as_before() {
    let bob = Bob::new();
    let old = HYBRID_ONE_TIME_KEY_ALGORITHM.into();
    let mut device = DeviceData::try_from(&bob.account.device_keys()).unwrap();
    assert_eq!(device.one_time_key_algorithm(), old);
    assert_eq!(DeviceData::from_account(&bob.account).one_time_key_algorithm(), old);
    assert_matches!(bob.certificate(true).await, Err(NotHybrid::FirstVersion));
    assert!(!is_refused(&device, &bob.claim(&old, true)));

    // Once it says that it signs them twice, the server can't go back.
    assert!(device.set_hybrid(Some(bob.certificate(false).await.unwrap())));
    assert!(!device.set_hybrid(None));
    assert_eq!(device.one_time_key_algorithm(), one_time_key_algorithm());
    assert!(is_refused(&device, &bob.claim(&old, true)));
}

/// An account from before the second signature makes new keys at the first
/// answer to a sync, also if that says nothing of the keys. The old keys go on
/// working.
#[async_test]
async fn test_an_account_from_before_makes_new_keys() {
    let bob = Bob::new();
    let old = bob.claim(&HYBRID_ONE_TIME_KEY_ALGORITHM.into(), true);
    let mut account = bob.account;
    account.mark_as_shared();
    let mut stored = json!(account.pickle());
    stored.as_object_mut().unwrap().remove("signs_keys_twice").unwrap();

    let mut account = Account::from_pickle(serde_json::from_value(stored).unwrap()).unwrap();
    assert!(!account.signs_keys_twice());
    // These wait for an answer. The server may have them already.
    let (_, waiting, _) = account.keys_for_upload();
    assert_eq!(waiting.len(), 50);

    account.update_key_counts(&BTreeMap::new(), None, false);
    assert!(account.signs_keys_twice());
    let (_, one_time_keys, fallback_keys) = account.keys_for_upload();
    assert_eq!((one_time_keys.len(), fallback_keys.len()), (50, 2));
    assert!(waiting.keys().all(|id| !one_time_keys.contains_key(id)));
    assert!(one_time_keys.keys().all(|id| id.algorithm() == one_time_key_algorithm()));

    // Only once, and it's remembered.
    account.mark_keys_as_published();
    account.update_uploaded_key_count(50);
    account.update_key_counts(&BTreeMap::new(), None, false);
    let mut account = Account::from_pickle(account.pickle()).unwrap();
    account.update_key_counts(&BTreeMap::new(), None, false);
    let (_, one_time_keys, fallback_keys) = account.keys_for_upload();
    assert!(one_time_keys.is_empty() && fallback_keys.is_empty());

    // Someone got a key before that, and writes now.
    let alice = alice();
    let device = DeviceData::from_account(&account);
    let mut session = alice.create_outbound_session(&device, &old, alice.device_keys()).unwrap();
    let OlmMessage::PreKey(message) = session.encrypt_helper("Hello").await.unwrap() else {
        panic!()
    };
    let result = account
        .create_inbound_session(alice.identity_keys().curve25519, account.device_keys(), &message)
        .unwrap();
    assert_eq!(result.plaintext, "Hello");
}

/// Someone has just signed in. Alice asks for a key while she knows nothing of their certificate, and
/// it arrives before the answer does. Nothing is wrong with the device then, so she asks once more.
#[async_test]
async fn test_a_device_that_is_approved_during_the_claim_is_asked_again() {
    let bob = Bob::new();
    let alice = OlmMachine::new(user_id!("@alice:localhost"), device_id!("ALICE")).await;
    let asked = async || {
        let request = alice.get_missing_sessions(iter::once(bob.account.user_id())).await.unwrap();
        request.map(|(id, request)| {
            (id, request.one_time_keys[bob.account.user_id()][bob.account.device_id()].clone())
        })
    };
    let answer = async |id: OwnedTransactionId, algorithm: OneTimeKeyAlgorithm| {
        let keys = bob.claim(&algorithm, algorithm.as_str() == HYBRID_ONE_TIME_KEY_ALGORITHM);
        assert_eq!(keys.len(), 1);
        let device = (bob.account.device_id().to_owned(), keys);
        let user = (bob.account.user_id().to_owned(), BTreeMap::from([device]));
        let response = claim_keys::v3::Response::new(BTreeMap::from([user]));
        alice.mark_request_as_sent(&id, &response).await.unwrap();
    };

    let unknown = DeviceData::try_from(&bob.account.device_keys()).unwrap();
    alice.store().save_device_data(&[unknown]).await.unwrap();
    let (id, algorithm) = asked().await.unwrap();
    assert_eq!(algorithm.as_str(), HYBRID_ONE_TIME_KEY_ALGORITHM);

    alice.store().save_device_data(&[bob.device().await]).await.unwrap();
    answer(id, algorithm).await;

    // At once, and not only after the pause for a device that gave a bad key.
    let (id, algorithm) = asked().await.expect("Bob's device was given up");
    assert_eq!(algorithm.as_str(), SIGNED_HYBRID_ONE_TIME_KEY_ALGORITHM);
    answer(id, algorithm).await;
    assert!(asked().await.is_none());
}
