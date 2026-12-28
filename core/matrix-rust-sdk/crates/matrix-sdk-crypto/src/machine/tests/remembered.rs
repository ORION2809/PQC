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

//! Tests for what the post-quantum mode remembers about Megolm sessions.

use std::{assert_matches, sync::Arc};

use matrix_sdk_common::deserialized_responses::UnableToDecryptReason;
use matrix_sdk_test::async_test;
use ruma::{
    EventId, RoomId, UserId, device_id, event_id, events::room::message::RoomMessageEventContent,
    room_id, serde::Raw, user_id,
};
use serde_json::{Value, json};
use vodozemac::Ed25519Keypair;

use crate::{
    DecryptionSettings, MegolmError, OlmMachine, OlmMachineBuilder, RoomEventDecryptionResult,
    TrustRequirement,
    olm::{InboundGroupSession, SenderData},
    store::MemoryStore,
    types::{EventEncryptionAlgorithm, events::room::encrypted::RoomEncryptedEventContent},
    utilities::json_convert,
};

const SETTINGS: DecryptionSettings =
    DecryptionSettings { sender_device_trust_requirement: TrustRequirement::CrossSigned };

fn room() -> &'static RoomId {
    room_id!("!room:localhost")
}

fn alice() -> &'static UserId {
    user_id!("@alice:localhost")
}

/// Someone with a session for the room.
async fn person(user_id: &UserId) -> OlmMachine {
    let machine = OlmMachine::new(user_id, device_id!("DEVICE")).await;
    machine.create_outbound_group_session_with_defaults_test_helper(room()).await.unwrap();
    machine
}

/// The session of `from`, as `owner` sent it to us.
async fn session_sent_by(
    from: &OlmMachine,
    owner: &OlmMachine,
    verified: bool,
) -> InboundGroupSession {
    let session = from.inner.group_session_manager.get_outbound_group_session(room()).unwrap();
    let (user, device) = (owner.user_id(), owner.device_id());
    let master_key = Ed25519Keypair::new().public_key();
    let sender_data = if verified {
        SenderData::sender_verified(user, device, master_key)
    } else {
        SenderData::sender_unverified(user, device, master_key)
    };
    let keys = owner.identity_keys();

    InboundGroupSession::new(
        keys.curve25519,
        keys.ed25519,
        room(),
        &session.session_key().await,
        sender_data,
        None,
        EventEncryptionAlgorithm::MegolmV1AesSha2,
        None,
        false,
    )
    .unwrap()
}

async fn receive(machine: &OlmMachine, session: InboundGroupSession) {
    let session = machine.store().merge_received_group_session(session).await.unwrap();
    let session = session.expect("The application should hear about the session");
    machine.store().save_inbound_group_sessions(&[session]).await.unwrap();
}

async fn encrypt(machine: &OlmMachine, text: &str) -> Raw<RoomEncryptedEventContent> {
    let content = RoomMessageEventContent::text_plain(text);
    machine.encrypt_room_event(room(), content).await.unwrap().content.cast_unchecked()
}

fn event(content: &Raw<RoomEncryptedEventContent>, sender: &UserId, event_id: &str) -> Value {
    json!({
        "type": "m.room.encrypted", "event_id": event_id, "sender": sender,
        "origin_server_ts": 1u32, "content": content,
    })
}

async fn read(machine: &OlmMachine, event: &Value) -> Result<String, MegolmError> {
    let event = json_convert(event).unwrap();
    let event = machine.decrypt_room_event(&event, room(), &SETTINGS).await?;
    let event: Value = event.event.deserialize_as_unchecked().unwrap();
    Ok(event["content"]["body"].as_str().unwrap().to_owned())
}

#[async_test]
async fn test_a_message_belongs_to_one_event() {
    let bob = person(user_id!("@bob:localhost")).await;
    let store = Arc::new(MemoryStore::new());
    let start = async || {
        OlmMachineBuilder::new(alice(), device_id!("DEVICE"))
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap()
    };
    let machine = start().await;
    receive(&machine, session_sent_by(&bob, &bob, false).await).await;

    // Bob says the same thing many times. Each of them is a message of its own.
    let mut messages = Vec::new();
    for _ in 0..20 {
        messages.push(encrypt(&bob, "Yes").await);
    }
    for (number, content) in messages.iter().enumerate() {
        let event = event(content, bob.user_id(), &format!("$original{number}"));
        assert_eq!(read(&machine, &event).await.unwrap(), "Yes");
    }

    // It stays like this after a restart.
    for machine in [machine, start().await] {
        for number in [0, 1, 19] {
            let original = event(&messages[number], bob.user_id(), &format!("$original{number}"));
            let copy = event(&messages[number], bob.user_id(), &format!("$copy{number}"));

            assert_matches!(read(&machine, &copy).await, Err(MegolmError::RepeatedMessage));
            assert_eq!(read(&machine, &original).await.unwrap(), "Yes");

            let result = machine
                .try_decrypt_room_event(&json_convert(&copy).unwrap(), room(), &SETTINGS)
                .await
                .unwrap();
            assert_matches!(result, RoomEventDecryptionResult::UnableToDecrypt(info)
                if info.reason == UnableToDecryptReason::RepeatedMessage);
        }
    }
}

/// A session of somebody else can be longer than ours ever are.
#[async_test]
async fn test_every_message_of_a_long_session_is_remembered() {
    let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;
    let is_first = async |index: u32, event_id: &str| {
        let event_id = <&EventId>::try_from(event_id).unwrap();
        machine
            .store()
            .is_first_event_of_message(room(), "session", index, alice(), event_id)
            .await
            .unwrap()
    };

    for index in (0..300).chain([u32::MAX]) {
        assert!(is_first(index, &format!("$original{index}")).await);
    }
    for index in (0..300).chain([u32::MAX]) {
        assert!(!is_first(index, &format!("$copy{index}")).await);
        assert!(is_first(index, &format!("$original{index}")).await);
    }
}

#[async_test]
async fn test_an_own_message_belongs_to_the_event_it_became() {
    let bob = person(user_id!("@bob:localhost")).await;
    // Messages of one's own come from a verified device.
    receive(&bob, session_sent_by(&bob, &bob, true).await).await;
    let content = encrypt(&bob, "Hello").await;
    bob.mark_message_as_sent(room(), &content, event_id!("$original")).await.unwrap();

    let copy = event(&content, bob.user_id(), "$copy");
    assert_matches!(read(&bob, &copy).await, Err(MegolmError::RepeatedMessage));
    let original = event(&content, bob.user_id(), "$original");
    assert_eq!(read(&bob, &original).await.unwrap(), "Hello");
}
