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

//! Tests for comparing pictures that depend on the keys they are about.

use std::sync::Arc;

use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{TransactionId, api::client::keys::get_keys::v3::Response, device_id};
use serde_json::{Value, json};
use vodozemac::{Ed25519SecretKey, MlDsaRole};

use super::signed_sessions::{Person, alice, bob, both};
use crate::{
    LocalTrust, OlmMachineBuilder, Sas, VerificationRequest,
    identities::certificate::{HybridSigner, certify, testing::require_certificates},
    olm::PrivateCrossSigningIdentity,
    store::MemoryStore,
    types::{
        DeviceKeys,
        requests::{AnyOutgoingRequest, OutgoingVerificationRequest, ToDeviceRequest},
    },
};

const KEY: &str = "io.github.orion2809.ml_dsa_65";
const PROTOCOL: &str = "io.github.orion2809.curve25519-hkdf-sha256.hybrid.1";

/// What the server does with the messages on their way.
type Meddle<'a> = &'a dyn Fn(&mut Value);

fn nothing(_: &mut Value) {}

/// Bring one message to the other device.
async fn bring(from: &Person, to: &Person, request: &ToDeviceRequest, meddle: Meddle<'_>) {
    let Some(content) = request.messages.get(to.user()).and_then(|all| all.values().next()) else {
        return;
    };
    let mut event = json!({
        "sender": from.user(),
        "type": request.event_type,
        "content": content,
    });
    meddle(&mut event);
    to.sync(vec![serde_json::from_value(event).unwrap()]).await;
}

async fn send(
    from: &Person,
    to: &Person,
    request: OutgoingVerificationRequest,
    meddle: Meddle<'_>,
) {
    let OutgoingVerificationRequest::ToDevice(request) = request else { panic!("not a device") };
    bring(from, to, &request, meddle).await;
}

/// Send all that waits, on both sides, until there's nothing more.
async fn talk(a: &Person, b: &Person, meddle: Meddle<'_>) {
    for (from, to) in [(a, b), (b, a), (a, b), (b, a), (a, b), (b, a)] {
        for request in from.machine.outgoing_requests().await.unwrap() {
            if let AnyOutgoingRequest::ToDeviceRequest(content) = request.request() {
                if content.event_type.to_string().starts_with("m.key.verification") {
                    let answer =
                        ruma::api::client::to_device::send_event_to_device::v3::Response::new();
                    from.machine.mark_request_as_sent(request.request_id(), &answer).await.unwrap();
                    bring(from, to, content, meddle).await;
                }
            }
        }
    }
}

/// `a` asks `b` to compare, up to the pictures.
struct Comparison {
    requests: [VerificationRequest; 2],
    sas: Option<[Sas; 2]>,
}

impl Comparison {
    async fn start(a: &Person, b: &Person, meddle: Meddle<'_>) -> Self {
        Self::start_and_show(a, b, meddle, false).await
    }

    /// With `later`, `b` hears of the certificate of `a` only after the request.
    async fn start_and_show(a: &Person, b: &Person, meddle: Meddle<'_>, later: bool) -> Self {
        let device = a.machine.get_device(b.user(), b.machine.device_id(), None).await;
        let (ours, request) = device.unwrap().unwrap().request_verification();
        send(a, b, request, meddle).await;
        let theirs = b.machine.get_verification_request(a.user(), ours.flow_id().as_str()).unwrap();
        if later {
            a.show_to(b, true).await;
        }
        send(b, a, theirs.accept().unwrap(), meddle).await;

        let started = ours.start_sas().await.unwrap();
        let mut sas = None;
        if let Some((first, request)) = started {
            send(a, b, request, meddle).await;
            let flow = ours.flow_id().as_str();
            if let Some(second) = b.machine.get_verification(a.user(), flow) {
                let second = *second.sas_v1().unwrap();
                send(b, a, second.accept().unwrap(), meddle).await;
                talk(a, b, meddle).await;
                sas = Some([first, second]);
            }
        }
        talk(a, b, meddle).await;

        Self { requests: [ours, theirs], sas }
    }

    /// The pictures that each side sees.
    fn pictures(&self) -> [Option<[u8; 7]>; 2] {
        let sas = self.sas.as_ref().unwrap();
        [sas[0].emoji_index(), sas[1].emoji_index()]
    }

    fn are_same(&self) -> bool {
        let [first, second] = self.pictures();
        let decimals = self.sas.as_ref().unwrap().each_ref().map(|sas| sas.decimals().unwrap());
        assert_eq!(first == second, decimals[0] == decimals[1]);
        first.unwrap() == second.unwrap()
    }

    /// Both sides say that the pictures are the same. Returns who then signs
    /// the other one's identity.
    async fn confirm(&self, a: &Person, b: &Person) -> [bool; 2] {
        for (sas, from, to) in
            [(&self.sas.as_ref().unwrap()[0], a, b), (&self.sas.as_ref().unwrap()[1], b, a)]
        {
            for request in sas.confirm().await.unwrap().0 {
                send(from, to, request, &nothing).await;
            }
        }
        talk(a, b, &nothing).await;

        [signs(a, b).await, signs(b, a).await]
    }

    fn was_refused(&self) -> bool {
        self.sas.is_none()
            && self.requests.iter().all(|request| {
                request.cancel_info().is_some_and(|info| {
                    info.cancel_code()
                        == &ruma::events::key::verification::cancel::CancelCode::UnknownMethod
                })
            })
    }
}

async fn signs(who: &Person, whom: &Person) -> bool {
    let requests = who.machine.outgoing_requests().await.unwrap();
    requests.iter().any(|request| match request.request() {
        AnyOutgoingRequest::SignatureUpload(upload) => upload.signed_keys.contains_key(whom.user()),
        _ => false,
    })
}

/// The server shows these devices as those of the account that `owner` has.
async fn show(devices: &[DeviceKeys], owner: &PrivateCrossSigningIdentity, to: &Person) {
    let public = owner.to_public_identity().await.unwrap();
    let user = owner.user_id();
    let devices: serde_json::Map<String, Value> =
        devices.iter().map(|keys| (keys.device_id.to_string(), json!(keys))).collect();
    let response = ruma_response_from_json::<Response>(&json!({
        "device_keys": { user: devices },
        "master_keys": { user: public.master_key() },
        "self_signing_keys": { user: public.self_signing_key() },
        "user_signing_keys": { user: public.user_signing_key() },
    }));
    to.machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
}

async fn people() -> (Person, Person) {
    let (alice, bob) = both().await;
    for person in [&alice, &bob] {
        person.has_uploaded().await;
        show(&[person.device_keys(true).await], &person.identity, person).await;
    }
    (alice, bob)
}

#[async_test]
async fn test_the_same_keys_give_the_same_pictures() {
    let (alice, bob) = people().await;
    let comparison = Comparison::start(&alice, &bob, &nothing).await;
    assert!(comparison.are_same());
    assert!(!signs(&alice, &bob).await && !signs(&bob, &alice).await);
    assert_eq!(comparison.confirm(&alice, &bob).await, [true, true]);
}

/// A certificate for Bob's device made by someone who has all his Ed25519 and
/// X25519 keys. Either the ML-DSA keys of the identity are others, or the one of
/// the device.
async fn with_false_keys(bob: &Person, of_identity: bool) -> DeviceKeys {
    let forger = Ed25519SecretKey::new();
    let seeds = [
        bob.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
        bob.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed(),
    ];
    let [master, self_signing] = seeds.map(|seed| Ed25519SecretKey::from_base64(&seed).unwrap());
    let mut keys = bob.device_keys(false).await;
    if of_identity {
        certify(
            &mut keys,
            &bob.account().await.ml_dsa_65_key().unwrap(),
            &HybridSigner::with_other_key(&master, &forger),
            &HybridSigner::with_other_key(&self_signing, &forger),
        )
        .unwrap();
    } else {
        certify(
            &mut keys,
            &forger.ml_dsa_65(MlDsaRole::Device),
            &HybridSigner::new(&master, MlDsaRole::Master),
            &HybridSigner::new(&self_signing, MlDsaRole::SelfSigning),
        )
        .unwrap();
    }
    keys
}

/// The server shows Alice other keys in Bob's name, and lets all messages pass.
#[async_test]
async fn test_other_keys_give_other_pictures() {
    require_certificates();
    for (what, alice_starts) in [
        ("all", true),
        ("identity", true),
        ("identity", false),
        ("device", true),
        ("device", false),
    ] {
        let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
        for person in [&alice, &bob] {
            person.has_uploaded().await;
            show(&[person.device_keys(true).await], &person.identity, person).await;
        }
        if what == "all" {
            let another = Person::new(self::bob()).await;
            another.show_to(&alice, true).await;
        } else {
            let keys = with_false_keys(&bob, what == "identity").await;
            show(&[keys], &bob.identity, &alice).await;
        }
        alice.show_to(&bob, true).await;

        let (a, b) = if alice_starts { (&alice, &bob) } else { (&bob, &alice) };
        let comparison = Comparison::start(a, b, &nothing).await;
        assert!(!comparison.are_same(), "{what}, {alice_starts}");
    }
}

/// The keys change while the people look at the pictures.
#[async_test]
async fn test_only_what_was_compared_is_marked_as_checked() {
    let (alice, bob) = people().await;
    let comparison = Comparison::start(&alice, &bob, &nothing).await;
    assert!(comparison.are_same());

    let keys = with_false_keys(&bob, true).await;
    show(&[keys], &bob.identity, &alice).await;

    assert_eq!(comparison.confirm(&alice, &bob).await, [false, true]);
}

/// The other app is older, or the server says so.
#[async_test]
async fn test_older_ways_of_comparing_are_refused() {
    let (alice, bob) = people().await;
    let older = |event: &mut Value| {
        if event["type"] == "m.key.verification.start" {
            let protocols = &mut event["content"]["key_agreement_protocols"];
            assert_eq!(*protocols, json!([PROTOCOL]));
            *protocols = json!(["curve25519-hkdf-sha256"]);
        }
    };
    let comparison = Comparison::start(&alice, &bob, &older).await;
    assert!(comparison.was_refused());

    // An older app that is asked with the new one answers in the same way. And if the answer says
    // that it took the older one, nothing is shown.
    let older = |event: &mut Value| {
        if event["type"] == "m.key.verification.accept" {
            event["content"]["key_agreement_protocol"] = json!("curve25519-hkdf-sha256");
        }
    };
    for person in [&alice, &bob] {
        person.sync(vec![]).await;
    }
    let comparison = Comparison::start(&bob, &alice, &older).await;
    assert_eq!(comparison.pictures(), [None, None]);
}

/// Without a certificate there's nothing to compare.
#[async_test]
async fn test_a_contact_without_a_certificate_can_not_be_compared() {
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, false).await;
    bob.show_to(&alice, false).await;
    require_certificates();
    for person in [&alice, &bob] {
        person.has_uploaded().await;
        show(&[person.device_keys(true).await], &person.identity, person).await;
    }
    let comparison = Comparison::start(&alice, &bob, &nothing).await;
    assert!(comparison.was_refused());

    // Only one of them has it.
    for person in [&alice, &bob] {
        person.sync(vec![]).await;
    }
    alice.show_to(&bob, true).await;
    assert!(Comparison::start(&alice, &bob, &nothing).await.was_refused());
    for person in [&alice, &bob] {
        person.sync(vec![]).await;
    }
    assert!(Comparison::start(&bob, &alice, &nothing).await.was_refused());
}

/// A device that was approved a moment ago: its request can be faster than its certificate.
#[async_test]
async fn test_a_certificate_may_come_after_the_request() {
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    require_certificates();
    for person in [&alice, &bob] {
        person.has_uploaded().await;
        show(&[person.device_keys(true).await], &person.identity, person).await;
    }
    alice.show_to(&bob, false).await;
    bob.show_to(&alice, true).await;
    let comparison = Comparison::start_and_show(&alice, &bob, &nothing, true).await;
    assert!(comparison.are_same());
    assert_eq!(comparison.confirm(&alice, &bob).await, [true, true]);
}

/// Alice's phone, and a laptop on which she has just signed in.
async fn phone_and_laptop() -> (Person, Person) {
    require_certificates();
    let phone = Person::new(alice()).await;
    let store = Arc::new(MemoryStore::new());
    let builder = OlmMachineBuilder::new(alice(), device_id!("LAPTOP"));
    let machine = builder.with_crypto_store(store.clone()).build().await.unwrap();
    let identity = PrivateCrossSigningIdentity::empty(alice());
    let laptop = Person { machine, store, identity };
    laptop.make_keys().await;

    let devices = [phone.device_keys(true).await, laptop.account().await.device_keys()];
    show(&devices, &phone.identity, &phone).await;
    show(&devices, &phone.identity, &laptop).await;
    phone.has_uploaded().await;
    (phone, laptop)
}

/// The new device shows its key, whoever starts. After the comparison it's
/// approved, and gets the account's secrets over a session with signatures.
#[async_test]
async fn test_a_new_device_of_our_own_shows_its_key() {
    for laptop_starts in [true, false] {
        let (phone, laptop) = phone_and_laptop().await;
        let (a, b) = if laptop_starts { (&laptop, &phone) } else { (&phone, &laptop) };
        let comparison = Comparison::start(a, b, &nothing).await;
        assert!(comparison.are_same());
        // Nothing is stored before both said yes.
        assert!(phone.device_of(&laptop).await.hybrid().is_none());
        comparison.confirm(a, b).await;

        let device = phone.device_of(&laptop).await;
        let key = laptop.account().await.ml_dsa_65_key().unwrap();
        assert_eq!(&device.hybrid().unwrap().ml_dsa_key, key.public_key());
        let get = async |who: &Person, whom: &Person| {
            let device = who.machine.get_device(alice(), whom.machine.device_id(), None).await;
            device.unwrap().unwrap()
        };
        assert!(get(&phone, &laptop).await.is_verified());
        assert!(get(&laptop, &phone).await.is_verified());

        let mut asked = 0;
        for request in laptop.machine.outgoing_requests().await.unwrap() {
            if let AnyOutgoingRequest::ToDeviceRequest(request) = request.request() {
                bring(&laptop, &phone, request, &nothing).await;
                asked += 1;
            }
        }
        assert!(asked >= 3);
        assert!(phone.open_session_with_device(&laptop).await);
        phone.sync(vec![]).await;
        for request in phone.machine.outgoing_requests().await.unwrap() {
            if let AnyOutgoingRequest::ToDeviceRequest(request) = request.request() {
                bring(&phone, &laptop, request, &nothing).await;
            }
        }
        let status = laptop.machine.cross_signing_status().await;
        assert!(status.is_complete(), "{status:?}");
    }
}

/// Alice's laptop is lost, and she starts over with a new identity on her phone. The laptop
/// was compared before, which counted by itself, so it could ask for the new private keys.
#[async_test]
async fn test_a_compared_device_gets_nothing_of_a_new_identity() {
    let (phone, laptop) = phone_and_laptop().await;
    let comparison = Comparison::start(&laptop, &phone, &nothing).await;
    comparison.confirm(&laptop, &phone).await;
    assert_eq!(phone.device_of(&laptop).await.local_trust_state(), LocalTrust::Verified);

    let asks: Vec<_> = laptop.machine.outgoing_requests().await.unwrap();
    phone.machine.bootstrap_cross_signing(true).await.unwrap();
    assert_ne!(phone.device_of(&laptop).await.local_trust_state(), LocalTrust::Verified);
    let own = phone.device_of(&phone).await;
    assert_eq!(own.local_trust_state(), LocalTrust::Verified);

    for request in asks {
        if let AnyOutgoingRequest::ToDeviceRequest(request) = request.request() {
            bring(&laptop, &phone, request, &nothing).await;
        }
    }
    assert!(phone.open_session_with_device(&laptop).await);
    phone.sync(vec![]).await;
    for request in phone.machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(request) = request.request() {
            bring(&phone, &laptop, request, &nothing).await;
        }
    }
    let status = laptop.machine.cross_signing_status().await;
    assert!(!status.has_master && !status.has_self_signing && !status.has_user_signing);
}

/// While the people look at the pictures, a certificate appears that gives the
/// new device another key than the one that they compare.
#[async_test]
async fn test_a_new_device_that_got_another_key_is_not_approved() {
    let (phone, laptop) = phone_and_laptop().await;
    let comparison = Comparison::start(&laptop, &phone, &nothing).await;
    assert!(comparison.are_same());

    let seeds = [
        phone.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
        phone.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed(),
    ];
    let [master, self_signing] = seeds.map(|seed| Ed25519SecretKey::from_base64(&seed).unwrap());
    let other = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Device);
    let mut keys = laptop.account().await.device_keys();
    phone.identity.sign_device_keys(&mut keys).await.unwrap();
    certify(
        &mut keys,
        &other,
        &HybridSigner::new(&master, MlDsaRole::Master),
        &HybridSigner::new(&self_signing, MlDsaRole::SelfSigning),
    )
    .unwrap();
    show(&[phone.device_keys(true).await, keys], &phone.identity, &phone).await;
    let shown = phone.device_of(&laptop).await.hybrid().unwrap().ml_dsa_key.clone();
    assert_eq!(&shown, other.public_key());

    comparison.confirm(&laptop, &phone).await;
    let device = phone.device_of(&laptop).await;
    assert_ne!(device.local_trust_state(), LocalTrust::Verified);
    assert_eq!(device.hybrid().unwrap().ml_dsa_key, shown);
}

/// The server puts another key in its place, or takes it out.
#[async_test]
async fn test_a_new_device_with_another_key_is_not_the_same() {
    let false_key = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Device).public_key().to_base64();
    let other = |event: &mut Value| {
        let from_laptop = event["content"]["from_device"] == "LAPTOP";
        if from_laptop && event["content"].get(KEY).is_some() {
            event["content"][KEY] = json!(false_key);
        }
    };
    let without = |event: &mut Value| {
        event["content"].as_object_mut().unwrap().remove(KEY);
    };
    let unreadable = |event: &mut Value| {
        if event["content"].get(KEY).is_some() {
            event["content"][KEY] = json!("AAAA");
        }
    };
    for laptop_starts in [true, false] {
        let (phone, laptop) = phone_and_laptop().await;
        laptop.has_uploaded().await;
        let (a, b) = if laptop_starts { (&laptop, &phone) } else { (&phone, &laptop) };
        assert!(!Comparison::start(a, b, &other).await.are_same());

        let meddles: [Meddle<'_>; 2] = [&without, &unreadable];
        for meddle in meddles {
            let (phone, laptop) = phone_and_laptop().await;
            laptop.has_uploaded().await;
            let (a, b) = if laptop_starts { (&laptop, &phone) } else { (&phone, &laptop) };
            assert!(Comparison::start(a, b, meddle).await.was_refused());
            assert!(phone.device_of(&laptop).await.hybrid().is_none());
        }
    }
}

/// Nobody else's device gets in with a key that it shows.
#[async_test]
async fn test_a_key_that_a_contact_shows_does_not_count() {
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, false).await;
    require_certificates();
    for person in [&alice, &bob] {
        person.has_uploaded().await;
        show(&[person.device_keys(true).await], &person.identity, person).await;
    }
    let key = bob.account().await.ml_dsa_65_key().unwrap().public_key().to_base64();
    let meddle = |event: &mut Value| {
        if event["sender"] == "@bob:localhost" && event["content"].get("from_device").is_some() {
            event["content"][KEY] = json!(key);
        }
    };
    assert!(Comparison::start(&bob, &alice, &meddle).await.was_refused());
}
