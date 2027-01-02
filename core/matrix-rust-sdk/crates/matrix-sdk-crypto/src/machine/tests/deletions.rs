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

//! Tests for deletions that prove who asked for them.

use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, TransactionId, UserId, api::client::keys::get_keys::v3::Response, device_id,
    event_id, events::AnyMessageLikeEventContent, room_id, serde::Raw, user_id,
};
use serde_json::{Value, json};

use crate::{
    Account, EncryptionSettings, Here, NAMED_DELETIONS, OlmMachine, SIGNED_DELETIONS,
    olm::PrivateCrossSigningIdentity,
    types::{DeviceKeys, events::room::encrypted::EncryptedEvent},
};

pub(super) fn alice() -> &'static UserId {
    user_id!("@alice:localhost")
}

pub(super) fn bob() -> &'static UserId {
    user_id!("@bob:localhost")
}

/// The server shows someone's identity and devices.
pub(super) async fn show(
    machine: &OlmMachine,
    identity: &PrivateCrossSigningIdentity,
    devices: &[DeviceKeys],
) {
    let user = identity.user_id();
    let public = identity.to_public_identity().await.unwrap();
    let devices: serde_json::Map<String, Value> =
        devices.iter().map(|device| (device.device_id.to_string(), json!(device))).collect();
    let mut answer = json!({
        "device_keys": { user: devices },
        "master_keys": { user: public.master_key() },
        "self_signing_keys": { user: public.self_signing_key() },
    });
    if user == machine.user_id() {
        answer["user_signing_keys"] = json!({ user: public.user_signing_key() });
    }
    let response: Response = ruma_response_from_json(&answer);
    machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
}

pub(super) async fn device(
    identity: &PrivateCrossSigningIdentity,
    name: &DeviceId,
    certificate: bool,
) -> DeviceKeys {
    let account = Account::with_device_id(identity.user_id(), name);
    let mut keys = account.device_keys();
    identity.sign_device_keys(&mut keys).await.unwrap();
    if certificate {
        let key = account.ml_dsa_65_key().unwrap();
        identity.certify_device(&mut keys, &key).await.unwrap();
    }
    keys
}

#[async_test]
async fn test_only_the_person_can_sign_a_deletion() {
    let (room, event) = (room_id!("!room:localhost"), event_id!("$message"));
    let named = |name: &str| Here { names: vec![name.to_owned()], has_to_be_named: false };
    let message = named("session/+:7");
    let machine = OlmMachine::new(alice(), device_id!("ALICE")).await;
    let bobs = OlmMachine::new(bob(), device_id!("BOB")).await;
    assert!(bobs.sign_deletion(room, event, message.names.clone()).await.is_none(), "it isn't approved yet");
    bobs.bootstrap_cross_signing(true).await.unwrap();
    let bobs_identity = bobs.inner.user_identity.lock().await.clone();
    let proof = bobs.sign_deletion(room, event, message.names.clone()).await.unwrap();

    let signed = async |user: &UserId, room, event, proof: &str| {
        machine.is_deletion_signed(user, room, event, &message, proof).await
    };
    assert!(!signed(bob(), room, event, &proof).await, "nobody knows Bob yet");
    show(&machine, &bobs_identity, &[device(&bobs_identity, device_id!("BOB"), true).await]).await;
    assert!(signed(bob(), room, event, &proof).await);

    // It's for this event, in this room, from this person.
    assert!(!signed(bob(), room, event_id!("$other"), &proof).await);
    assert!(!signed(bob(), room_id!("!other:localhost"), event, &proof).await);
    assert!(!signed(alice(), room, event, &proof).await);
    let carol = PrivateCrossSigningIdentity::new(user_id!("@carol:localhost").to_owned());
    show(&machine, &carol, &[]).await;
    assert!(!signed(carol.user_id(), room, event, &proof).await);
    // The server gave another one of Bob's messages to Alice under that ID.
    let another = named("session/+:3");
    assert!(!machine.is_deletion_signed(bob(), room, event, &another, &proof).await);
    let said = proof.replace(":7", ":3");
    assert!(!machine.is_deletion_signed(bob(), room, event, &another, &said).await);
    // Nobody knows any more which one it was, or Bob's device didn't.
    assert!(machine.is_deletion_signed(bob(), room, event, &Here::default(), &proof).await);
    let blind = bobs.sign_deletion(room, event, vec![]).await.unwrap();
    assert!(machine.is_deletion_signed(bob(), room, event, &another, &blind).await);
    // The server has all of the old ones, and a new message can come under an old ID.
    let another = Here { has_to_be_named: true, ..another };
    assert!(!machine.is_deletion_signed(bob(), room, event, &another, &blind).await);
    let message = Here { has_to_be_named: true, ..message.clone() };
    assert!(machine.is_deletion_signed(bob(), room, event, &message, &proof).await);
    let twice = (0..20).map(|index| format!("session/+:{index}")).collect();
    let proof_of_many = bobs.sign_deletion(room, event, twice).await.unwrap();
    assert!(machine.is_deletion_signed(bob(), room, event, &message, &proof_of_many).await);
    for reason in ["", "a typo", &proof[..proof.len() - 4], &proof.replace("deletion.2", "x")] {
        assert!(!signed(bob(), room, event, reason).await, "{reason}");
    }

    // The server invents another identity for Bob and signs with that.
    let invented = OlmMachine::new(bob(), device_id!("SERVER")).await;
    invented.bootstrap_cross_signing(true).await.unwrap();
    let invented_identity = invented.inner.user_identity.lock().await.clone();
    show(
        &machine,
        &invented_identity,
        &[device(&invented_identity, device_id!("SERVER"), true).await],
    )
    .await;
    let forged = invented.sign_deletion(room, event, message.names.clone()).await.unwrap();
    assert!(!signed(bob(), room, event, &forged).await);
    // And shows it to a new device of Bob's, which doesn't know yet who Bob is.
    let new = OlmMachine::new(bob(), device_id!("NEW")).await;
    let server = device(&invented_identity, device_id!("SERVER"), true).await;
    show(&new, &invented_identity, &[server]).await;
    assert!(new.get_identity(bob(), None).await.unwrap().is_some());
    assert!(!new.is_deletion_signed(bob(), room, event, &message, &forged).await);

    // Alice accepts that Bob started over.
    let identity = machine.get_identity(bob(), None).await.unwrap().unwrap().other().unwrap();
    identity.pin_current_master_key().await.unwrap();
    assert!(signed(bob(), room, event, &forged).await);
}

#[async_test]
async fn test_an_event_says_whether_its_deletion_will_be_signed() {
    let room = room_id!("!room:localhost");
    let machine = OlmMachine::new(alice(), device_id!("ALICE")).await;
    let says = async || {
        machine
            .share_room_key(room, [alice()].into_iter(), EncryptionSettings::default())
            .await
            .unwrap();
        let content = json!({ "msgtype": "m.text", "body": "Hello" });
        let content: Raw<AnyMessageLikeEventContent> = Raw::new(&content).unwrap().cast_unchecked();
        let encrypted =
            machine.encrypt_room_event_raw(room, "m.room.message", &content).await.unwrap();
        let event: Raw<EncryptedEvent> = Raw::new(&json!({
            "type": "m.room.encrypted", "event_id": "$message", "sender": alice(),
            "origin_server_ts": 1, "content": encrypted.content,
        }))
        .unwrap()
        .cast_unchecked();
        let outside = event.json().get().contains(SIGNED_DELETIONS);
        assert!(!outside, "it belongs inside the encryption");
        let settings = crate::DecryptionSettings {
            sender_device_trust_requirement: crate::TrustRequirement::Untrusted,
        };
        let decrypted = machine.decrypt_room_event(&event, room, &settings).await.unwrap();
        let says = |name| decrypted.event.get_field::<bool>(name).unwrap();
        assert_eq!(says(SIGNED_DELETIONS), says(NAMED_DELETIONS));
        says(SIGNED_DELETIONS)
    };

    assert_eq!(says().await, None, "this device isn't approved yet");
    machine.bootstrap_cross_signing(true).await.unwrap();
    let identity = machine.inner.user_identity.lock().await.clone();
    let own = device(&identity, device_id!("ALICE"), true).await;
    show(&machine, &identity, &[own.clone()]).await;
    assert_eq!(says().await, Some(true));

    // The server can say that another of Alice's devices has an older app. Then it could delete
    // whatever comes from here on.
    let older = device(&identity, device_id!("TABLET"), false).await;
    show(&machine, &identity, &[own, older]).await;
    assert_eq!(says().await, Some(true));
}

#[async_test]
async fn test_the_length_of_a_message_says_little() {
    let room = room_id!("!room:localhost");
    let machine = OlmMachine::new(alice(), device_id!("ALICE")).await;
    machine
        .share_room_key(room, [alice()].into_iter(), EncryptionSettings::default())
        .await
        .unwrap();
    let length = async |kind: &str, content: Value| {
        let content: Raw<AnyMessageLikeEventContent> = Raw::new(&content).unwrap().cast_unchecked();
        let encrypted = machine.encrypt_room_event_raw(room, kind, &content).await.unwrap();
        encrypted.content.get_field::<String>("ciphertext").unwrap().unwrap().len()
    };
    let text = async |letters: usize| {
        let content = json!({ "msgtype": "m.text", "body": "a".repeat(letters) });
        length("m.room.message", content).await
    };

    let short = text(1).await;
    assert_eq!(text(80).await, short);
    let to = json!({ "event_id": "$0123456789012345678901234567890123456789012", "key": "👍", "rel_type": "m.annotation" });
    assert_eq!(length("m.reaction", json!({ "m.relates_to": to })).await, short);
    // What the app adds to a change: whose words they are, and the new ones twice.
    let words = "b".repeat(100);
    let change = json!({
        "msgtype": "m.text", "body": words, "m.new_content": { "msgtype": "m.text", "body": words },
        "m.relates_to": to, "belongs_to": "c".repeat(64), "picture": "d".repeat(150),
    });
    assert_eq!(length("m.room.message", change).await, short);
    let lengths: std::collections::BTreeSet<_> =
        futures_util::future::join_all((1..90).map(|tens| text(tens * 20))).await.into_iter().collect();
    assert!((2..5).contains(&lengths.len()), "{lengths:?}");

    // As long as an event may be, so nothing is added.
    assert!(text(46_000).await < 65_000);
}

/// A member of a room could hide the server's own kind of deletion in there. Whether it counts was
/// looked at before anybody could open it.
#[async_test]
async fn test_nothing_is_deleted_from_inside_of_the_encryption() {
    let room = room_id!("!room:localhost");
    let machine = OlmMachine::new(alice(), device_id!("ALICE")).await;
    machine
        .share_room_key(room, [alice()].into_iter(), EncryptionSettings::default())
        .await
        .unwrap();
    let opens = async |kind: &str| {
        let content = json!({ "redacts": "$of_somebody_else", "body": "Hello" });
        let content: Raw<AnyMessageLikeEventContent> = Raw::new(&content).unwrap().cast_unchecked();
        let encrypted = machine.encrypt_room_event_raw(room, kind, &content).await.unwrap();
        let event: Raw<EncryptedEvent> = Raw::new(&json!({
            "type": "m.room.encrypted", "event_id": "$message", "sender": alice(),
            "origin_server_ts": 1, "content": encrypted.content,
        }))
        .unwrap()
        .cast_unchecked();
        let settings = crate::DecryptionSettings {
            sender_device_trust_requirement: crate::TrustRequirement::Untrusted,
        };
        machine.decrypt_room_event(&event, room, &settings).await.is_ok()
    };
    assert!(!opens("m.room.redaction").await);
    assert!(!opens("m.room.encrypted").await);
}
