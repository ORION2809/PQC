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

use matrix_sdk_common::deserialized_responses::{
    AlgorithmInfo, UnableToDecryptReason, VerificationLevel, VerificationState,
};
use matrix_sdk_test::async_test;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, RoomId, UserId, device_id, event_id,
    events::room::message::RoomMessageEventContent, room_id, serde::Raw, uint, user_id,
};
use serde_json::{Value, json};
use vodozemac::Ed25519Keypair;

use crate::{
    CollectStrategy, DecryptionSettings, EncryptionSettings, MegolmError, OlmMachine, OlmMachineBuilder, RoomEventDecryptionResult,
    TrustRequirement,
    olm::{
        InboundGroupSession, NOT_THE_ONLY_ONE, OutboundGroupSession, SenderData, SenderDataType,
    },
    store::{Came, MemoryStore, SenderOf, types::Changes},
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
            .is_first_event_of_message(room(), "session", index, alice(), event_id, b"words")
            .await
            .unwrap()
            == Came::AsThis
    };

    for index in (0..300).chain([u32::MAX]) {
        assert!(is_first(index, &format!("$original{index}")).await);
    }
    for index in (0..300).chain([u32::MAX]) {
        assert!(!is_first(index, &format!("$copy{index}")).await);
        assert!(is_first(index, &format!("$original{index}")).await);
    }
}

/// Somebody with an app of their own encrypts two messages at one index. People
/// get them in different order, and nobody may have only one without a word.
#[async_test]
async fn test_two_messages_with_one_name_are_both_there_and_say_so() {
    let bob = person(user_id!("@bob:localhost")).await;
    let machines =
        [OlmMachine::new(alice(), device_id!("DEVICE")).await, person(alice()).await];
    for machine in &machines {
        receive(machine, session_sent_by(&bob, &bob, false).await).await;
    }
    let session = bob.inner.group_session_manager.get_outbound_group_session(room()).unwrap();
    let before = session.pickle().await;
    let keys = bob.store().static_account().clone();
    let pay = encrypt(&bob, "I'll pay").await;
    let again = OutboundGroupSession::from_pickle(
        bob.device_id().to_owned(),
        keys.identity_keys,
        before,
    )
    .unwrap();
    let content = RoomMessageEventContent::text_plain("I won't pay");
    let content = Raw::new(&content).unwrap().cast_unchecked();
    let not = again.encrypt("m.room.message", &content).await.content;
    let (pay, not) = (event(&pay, bob.user_id(), "$pay"), event(&not, bob.user_id(), "$not"));

    for (machine, all) in machines.iter().zip([[&pay, &not], [&not, &pay]]) {
        for turn in 0..2 {
            for (at, event) in all.into_iter().enumerate() {
                let opened = json_convert(event).unwrap();
                let opened = machine.decrypt_room_event(&opened, room(), &SETTINGS).await.unwrap();
                let is_marked = opened.event.get_field::<bool>(NOT_THE_ONLY_ONE).unwrap();
                assert_eq!(is_marked, (at == 1).then_some(true), "{turn}");
            }
        }
        // The server can't make more of them.
        for one in all {
            let mut copy = one.clone();
            copy["event_id"] = "$copy".into();
            assert_matches!(read(machine, &copy).await, Err(MegolmError::RepeatedMessage));
        }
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

/// The server can pass on a new message under the ID of an old one. It's opened
/// then, but nobody gets to see it.
#[async_test]
async fn test_a_message_only_came_once_it_is_in_the_chat() {
    let bob = person(user_id!("@bob:localhost")).await;
    let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;
    receive(&machine, session_sent_by(&bob, &bob, false).await).await;
    let mut places = Vec::new();
    for id in ["$one", "$two", "$three"] {
        let content = encrypt(&bob, "Yes").await;
        places.push(crate::olm::place_of(&content).unwrap());
        assert_eq!(read(&machine, &event(&content, bob.user_id(), id)).await.unwrap(), "Yes");
    }
    let came = async |place: &str| machine.was_opened(room(), bob.user_id(), place).await.unwrap();
    for place in &places {
        assert_eq!(came(place).await, Some(false));
    }
    let two = (bob.user_id().to_owned(), places[1].clone());
    // Whoever else says it, for example in a copy, says nothing about Bob's.
    let theirs = (user_id!("@eve:localhost").to_owned(), places[2].clone());
    machine.note_in_chat(room(), &[two, theirs]).await.unwrap();
    assert_eq!(came(&places[0]).await, Some(false));
    assert_eq!(came(&places[1]).await, Some(true));
    assert_eq!(came(&places[2]).await, Some(false));

    // An own one is there as soon as it's sent.
    receive(&bob, session_sent_by(&bob, &bob, true).await).await;
    let content = encrypt(&bob, "Hello").await;
    bob.mark_message_as_sent(room(), &content, event_id!("$own")).await.unwrap();
    let place = crate::olm::place_of(&content).unwrap();
    assert_eq!(bob.was_opened(room(), bob.user_id(), &place).await.unwrap(), Some(true));
}

/// The server can fail the first time that a message goes out. The next one
/// names all of its tries then.
#[async_test]
async fn test_a_message_names_the_one_before_it_with_all_its_names() {
    let bob = person(user_id!("@bob:localhost")).await;
    let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;
    receive(&machine, session_sent_by(&bob, &bob, false).await).await;
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    let many: Vec<_> = (0..16).map(|number| format!("a:{number}")).collect();
    for (nth, (sent, after)) in [
        (names(&[]), Value::Null),
        (names(&["a:1"]), json!("a:1")),
        (names(&["a:2", "a:3"]), json!(["a:2", "a:3"])),
        // A server that refuses it so often doesn't keep it from being named.
        (many.clone(), json!([&many[..1], &many[2..]].concat())),
    ]
    .into_iter()
    .enumerate()
    {
        bob.set_last_sent(room(), &sent).await.unwrap();
        let event = event(&encrypt(&bob, "Yes").await, bob.user_id(), &format!("${nth}"));
        let event = json_convert(&event).unwrap();
        let event = machine.decrypt_room_event(&event, room(), &SETTINGS).await.unwrap();
        let said = event.event.get_field::<Value>(crate::olm::AFTER).unwrap();
        assert_eq!(said.unwrap_or_default(), after);
    }
}

/// Eve can read Bob's messages, so she can also send the key of his session to
/// Alice as if it were hers.
#[async_test]
async fn test_a_session_key_from_someone_else_changes_nothing_for_its_owner() {
    // What Alice knows about Eve.
    for eve_is_verified in [Some(true), Some(false), None] {
        for (eve_is_first, in_one_sync) in
            [(true, false), (false, false), (true, true), (false, true)]
        {
            let bob = person(user_id!("@bob:localhost")).await;
            let eve = person(user_id!("@eve:localhost")).await;
            let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;

            let from_bob = session_sent_by(&bob, &bob, false).await;
            let mut from_eve = session_sent_by(&bob, &eve, eve_is_verified == Some(true)).await;
            if eve_is_verified.is_none() {
                from_eve.sender_data = SenderData::unknown();
            }
            let session_id = from_bob.session_id().to_owned();
            let both = if eve_is_first { [from_eve, from_bob] } else { [from_bob, from_eve] };
            let store = machine.store();
            let mut received = Vec::new();
            for session in both {
                if let Some(session) = store.merge_received_group_session(session).await.unwrap() {
                    store.add_received_group_session(&mut received, session).await.unwrap();
                }
                if !in_one_sync {
                    store.save_inbound_group_sessions(&received).await.unwrap();
                    received.clear();
                }
            }
            store.save_inbound_group_sessions(&received).await.unwrap();

            let content = encrypt(&bob, "Hello").await;
            // A copy in Eve's name is Eve's own doing, and not in the way of
            // Bob's message.
            let copy = read(&machine, &event(&content, eve.user_id(), "$copy")).await;
            assert_eq!(copy.is_ok(), eve_is_verified.is_some());
            let original = event(&content, bob.user_id(), "$original");
            assert_eq!(read(&machine, &original).await.unwrap(), "Hello");

            // What is known about each of them stays theirs.
            for (sender, verified) in [(&bob, Some(false)), (&eve, eve_is_verified)] {
                let Some(verified) = verified else { continue };
                let info = machine
                    .get_session_encryption_info(room(), &session_id, sender.user_id())
                    .await
                    .unwrap();
                let expected = if verified {
                    VerificationState::Verified
                } else {
                    VerificationState::Unverified(VerificationLevel::UnverifiedIdentity)
                };
                assert_eq!(info.verification_state, expected);
                assert_matches!(&info.algorithm_info, AlgorithmInfo::MegolmV1AesSha2 { curve25519_key, .. }
                    if *curve25519_key == sender.identity_keys().curve25519.to_base64());
            }

            // Nobody else gets in.
            let forged = event(&content, user_id!("@mallory:localhost"), "$forged");
            assert_matches!(
                read(&machine, &forged).await,
                Err(MegolmError::SenderIdentityNotTrusted(_))
            );
        }
    }
}

/// The application tries messages again when it hears about a session.
#[async_test]
async fn test_a_second_owner_is_news() {
    let bob = person(user_id!("@bob:localhost")).await;
    let eve = person(user_id!("@eve:localhost")).await;
    let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;

    receive(&machine, session_sent_by(&bob, &eve, false).await).await;
    receive(&machine, session_sent_by(&bob, &bob, false).await).await;
}

/// A machine whose store was put back from a copy, before the outbound session
/// of `later` was used, or before it was made.
async fn earlier(later: &OlmMachine, with_session: bool) -> OlmMachine {
    let machine = OlmMachine::new(later.user_id(), later.device_id()).await;
    receive(&machine, session_sent_by(later, later, true).await).await;
    if with_session {
        let session = later.inner.group_session_manager.get_outbound_group_session(room()).unwrap();
        let keys = Arc::new(machine.identity_keys());
        let copy = OutboundGroupSession::from_pickle(
            machine.device_id().to_owned(),
            keys,
            session.pickle().await,
        );
        let mut changes = Changes::default();
        changes.outbound_group_sessions.push(copy.unwrap());
        machine.store().save_changes(changes).await.unwrap();
    }
    machine
}

#[async_test]
async fn test_a_later_message_of_our_own_shows_that_the_store_went_back() {
    let later = person(user_id!("@bob:localhost")).await;
    encrypt(&later, "before").await;
    let machine = earlier(&later, true).await;
    let ours = machine.encrypt_room_event(room(), RoomMessageEventContent::text_plain("a"));
    let ours = ours.await.unwrap().content.cast_unchecked();
    read(&machine, &event(&ours, machine.user_id(), "$ours")).await.unwrap();
    assert!(!machine.went_back().await.unwrap(), "that one is its own");

    encrypt(&later, "the same place").await;
    let content = encrypt(&later, "later").await;
    read(&machine, &event(&content, machine.user_id(), "$later")).await.unwrap();
    assert!(machine.went_back().await.unwrap());
    machine.goes_on().await.unwrap();
    assert!(!machine.went_back().await.unwrap());
}

/// A new room key that couldn't be shared isn't in the store, and was used for
/// the next message all the same. This device could never open that one, and the
/// app said that somebody uses a copy of it.
#[async_test]
async fn test_a_room_key_that_was_never_saved_encrypts_nothing() {
    let (alice, bob) = (person(alice()).await, user_id!("@bob:localhost"));
    let machine = OlmMachine::new(bob, device_id!("BOB")).await;
    let share = async |sharing_strategy| {
        let settings = EncryptionSettings { sharing_strategy, ..Default::default() };
        machine.share_room_key(room(), [alice.user_id(), bob].into_iter(), settings).await
    };
    // It fails, because this device hasn't been signed by anybody.
    share(CollectStrategy::IdentityBasedStrategy).await.unwrap_err();
    share(CollectStrategy::AllDevices).await.unwrap();

    let content = encrypt(&machine, "Hello").await;
    let mut ours = event(&content, bob, "$ours");
    ours["origin_server_ts"] = json!(u64::from(MilliSecondsSinceUnixEpoch::now().get()) + 1000);
    // Its key is here. Who wrote it isn't known for sure without that signature.
    assert_matches!(
        read(&machine, &ours).await,
        Err(MegolmError::SenderIdentityNotTrusted(VerificationLevel::UnsignedDevice))
    );
    assert!(!machine.went_back().await.unwrap());
}

/// The server can make up such messages, so it can't have the sessions replaced
/// again and again.
#[async_test]
async fn test_a_message_of_this_device_without_its_key_shows_it_once() {
    let bob = user_id!("@bob:localhost");
    let later = person(bob).await;
    let store = Arc::new(MemoryStore::new());
    let start = async || {
        OlmMachineBuilder::new(bob, later.device_id())
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap()
    };
    let machine = start().await;
    let content = encrypt(&later, "later").await;
    let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());

    // From someone else, and from another device.
    let others = person(alice()).await;
    let others = event(&encrypt(&others, "Hello").await, alice(), "$others");
    let second = OlmMachine::new(bob, device_id!("SECOND")).await;
    second.create_outbound_group_session_with_defaults_test_helper(room()).await.unwrap();
    let second = event(&encrypt(&second, "Hello").await, bob, "$second");
    for event in [others, second] {
        assert_matches!(read(&machine, &event).await, Err(MegolmError::MissingRoomKey(_)));
        assert!(!machine.went_back().await.unwrap());
    }

    // From before this store was made, and from a room whose keys went on purpose.
    let mut ours = event(&content, bob, "$later");
    assert_matches!(read(&machine, &ours).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(!machine.went_back().await.unwrap());
    machine.forget_room_keys(room()).await.unwrap();
    ours["origin_server_ts"] = json!(now + 60_000);
    assert_matches!(read(&machine, &ours).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(!machine.went_back().await.unwrap());
    ours["origin_server_ts"] = json!(now + 20 * 60 * 1000);
    assert_matches!(read(&machine, &ours).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(machine.went_back().await.unwrap());
    machine.goes_on().await.unwrap();
    assert_matches!(read(&machine, &ours).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(!machine.went_back().await.unwrap());

    // Nor whenever somebody reads what this device wrote in the lost time. But what
    // it writes from then on shows that somebody else has the same keys.
    let machine = start().await;
    assert_matches!(read(&machine, &ours).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(!machine.went_back().await.unwrap());
    let mut newer = ours.clone();
    let in_an_hour = u64::from(MilliSecondsSinceUnixEpoch::now().get()) + 60 * 60 * 1000;
    newer["origin_server_ts"] = json!(in_an_hour);
    assert_matches!(read(&machine, &newer).await, Err(MegolmError::MissingRoomKey(_)));
    assert!(machine.went_back().await.unwrap());
}

/// The answer to a message can get lost. Nobody knows then which of its tries
/// the server took.
#[async_test]
async fn test_a_message_that_went_out_twice_has_two_names() {
    let machine = person(alice()).await;
    let (one, other) = (ruma::TransactionId::new(), ruma::TransactionId::new());
    let tried = async |message: &ruma::TransactionId, name: &str| {
        machine.note_try(room(), message, name).await.unwrap()
    };
    assert_eq!(tried(&one, "a:0").await, ["a:0"]);
    assert_eq!(tried(&other, "a:1").await, ["a:1"]);
    assert_eq!(tried(&one, "a:2").await, ["a:0", "a:2"]);
    // Only the last ones are kept, of a message and of all of them.
    for number in 0..100 {
        let names = tried(&one, &format!("b:{number}")).await;
        assert!(names.len() <= 16);
        assert_eq!(*names.last().unwrap(), format!("b:{number}"));
    }
    for number in 0..100 {
        let another = ruma::TransactionId::new();
        assert_eq!(tried(&another, &format!("c:{number}")).await.len(), 1);
    }
    assert_eq!(tried(&one, "d:0").await, ["d:0"]);
}

/// Whoever has a removed device could write into the backup, and say there that
/// their session is Bob's.
#[async_test]
async fn test_a_copy_from_a_doubted_backup_says_nothing_about_its_owner() {
    let bob = person(user_id!("@bob:localhost")).await;
    let eve = person(user_id!("@eve:localhost")).await;
    let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;
    receive(&machine, session_sent_by(&eve, &eve, false).await).await;
    let store = machine.store();
    let forged = vec![session_sent_by(&eve, &bob, true).await];
    store.import_from_symmetric_backup(forged, "1", "key").await.unwrap();

    let content = encrypt(&eve, "Hello").await;
    let as_bob = event(&content, bob.user_id(), "$one");
    assert_eq!(read(&machine, &as_bob).await.unwrap(), "Hello");
    let long_ago = MilliSecondsSinceUnixEpoch(uint!(1));
    let later = MilliSecondsSinceUnixEpoch(MilliSecondsSinceUnixEpoch::now().0 + uint!(60_000));
    store.doubt_senders_from_backup("key", later).await.unwrap();
    store.doubt_senders_from_backup("another", long_ago).await.unwrap();
    assert!(read(&machine, &as_bob).await.is_ok());
    store.doubt_senders_from_backup("key", long_ago).await.unwrap();
    assert!(read(&machine, &as_bob).await.is_err());
    assert!(read(&machine, &event(&content, eve.user_id(), "$two")).await.is_ok());
}

/// A phone was lost and removed, and the user has a new one. The laptop was there
/// all the time, and says who sent what the new one got from the backup.
#[async_test]
async fn test_another_device_says_who_sent_what_came_from_a_doubted_backup() {
    let bob = person(user_id!("@bob:localhost")).await;
    let eve = person(user_id!("@eve:localhost")).await;
    let laptop = OlmMachine::new(alice(), device_id!("LAPTOP")).await;
    let phone = OlmMachine::new(alice(), device_id!("PHONE")).await;
    let content = encrypt(&bob, "Hello").await;
    receive(&laptop, session_sent_by(&bob, &bob, false).await).await;
    let restored = vec![session_sent_by(&bob, &bob, true).await];
    phone.store().import_from_doubted_backup(restored, "1", "key").await.unwrap();

    let who = async |machine: &OlmMachine| {
        let content: Value = serde_json::to_value(&content).unwrap();
        let id = content["session_id"].as_str().unwrap();
        let session = machine.store().get_inbound_group_session(room(), id).await.unwrap();
        session.unwrap().sender_data.to_type()
    };
    assert_eq!(who(&phone).await, SenderDataType::UnknownDevice);
    let asked = phone.store().sessions_without_sender().await.unwrap();
    assert_eq!(asked.len(), 1);
    assert!(laptop.store().sessions_without_sender().await.unwrap().is_empty());
    // One that doesn't know it either says nothing.
    assert!(phone.store().senders_of(&asked).await.unwrap().is_empty());
    let known = laptop.store().senders_of(&asked).await.unwrap();
    assert_eq!(known.len(), 1);
    let written = serde_json::to_string(&known).unwrap();
    let known: Vec<SenderOf> = serde_json::from_str(&written).unwrap();
    let says = device_id!("LAPTOP");
    assert_eq!(phone.store().take_senders_from(says, known.clone()).await.unwrap(), 1);
    assert_eq!(who(&phone).await, who(&laptop).await);
    assert_eq!(phone.store().take_senders_from(says, known.clone()).await.unwrap(), 0);
    assert!(phone.store().sessions_without_sender().await.unwrap().is_empty());
    // What another device said isn't passed on as its own.
    assert!(phone.store().senders_of(&asked).await.unwrap().is_empty());

    // It turns out that the laptop was in other hands by then.
    let later = MilliSecondsSinceUnixEpoch(MilliSecondsSinceUnixEpoch::now().0 + uint!(60_000));
    assert_eq!(phone.store().doubt_senders_from_device(says, later).await.unwrap(), 0);
    let long_ago = MilliSecondsSinceUnixEpoch(uint!(1));
    assert_eq!(phone.store().doubt_senders_from_device(says, long_ago).await.unwrap(), 1);
    assert_eq!(who(&phone).await, SenderDataType::UnknownDevice);

    // The server wrote somebody else's key into the backup under that name.
    let mut false_one: Value = serde_json::from_str(&written).unwrap();
    false_one[0]["sender_key"] = json!(eve.identity_keys().curve25519.to_base64());
    let false_one = serde_json::from_value(false_one).unwrap();
    assert_eq!(phone.store().take_senders_from(says, false_one).await.unwrap(), 0);
    // And if somebody else has passed it on as theirs, nobody says anything.
    receive(&laptop, session_sent_by(&bob, &eve, false).await).await;
    assert!(laptop.store().senders_of(&asked).await.unwrap().is_empty());
}

/// The copies of a session's key open the same messages.
#[async_test]
async fn test_a_forgotten_key_takes_its_copies_along() {
    let bob = person(user_id!("@bob:localhost")).await;
    let eve = person(user_id!("@eve:localhost")).await;
    for whole_room in [false, true] {
        let machine = OlmMachine::new(alice(), device_id!("DEVICE")).await;
        let session = session_sent_by(&bob, &bob, false).await;
        receive(&machine, session_sent_by(&bob, &eve, false).await).await;
        receive(&machine, session.clone()).await;
        let copy = async |owner: &OlmMachine| {
            machine.store().session_from_owner(&session, owner.user_id()).await.unwrap()
        };
        assert!(copy(&bob).await.is_some() && copy(&eve).await.is_some());

        if whole_room {
            machine.forget_room_keys(room()).await.unwrap();
        } else {
            assert!(machine.forget_room_key(room(), session.session_id()).await.unwrap());
        }
        assert!(copy(&bob).await.is_none() && copy(&eve).await.is_none());
    }
}

/// The disk is busy for a moment while an Olm message is opened, which the
/// server hands out only once.
#[async_test]
async fn test_a_busy_store_is_asked_once_more() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let asked = AtomicUsize::new(0);
    let ask = || async {
        match asked.fetch_add(1, Ordering::SeqCst) {
            0 | 1 => Err("database is locked"),
            _ => Ok(7),
        }
    };
    assert_eq!(crate::machine::until_the_store_answers(ask, |_| true).await, Ok(7));
    assert_eq!(asked.into_inner(), 3);

    // Something is wrong with the message itself. Whoever sent it keeps nobody waiting.
    let asked = AtomicUsize::new(0);
    let ask = || async {
        asked.fetch_add(1, Ordering::SeqCst);
        Err::<(), _>("another key")
    };
    let store = |error: &&str| *error == "database is locked";
    assert!(crate::machine::until_the_store_answers(ask, store).await.is_err());
    assert_eq!(asked.into_inner(), 1);
}
