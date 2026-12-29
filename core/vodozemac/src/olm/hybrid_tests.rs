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

//! Tests for Olm version 3, the hybrid post-quantum version.

use std::assert_matches;

use proptest::{prelude::*, strategy::ValueTree, test_runner::TestRunner};
use strass::assert_let;

use super::{
    Account, AccountPickle, DecryptionError, HybridPreKey, InboundCreationResult, OlmMessage,
    PreKeyMessage, Session, SessionConfig, SessionCreationError, SessionPickle,
};
use crate::{Curve25519PublicKey, DecodeError, Ed25519PublicKey, KeyId};

const V3: SessionConfig = SessionConfig::version_3();

fn pre_key(account: &mut Account) -> HybridPreKey {
    account.generate_one_time_keys(1);
    let key = account.hybrid_one_time_keys().into_values().next().unwrap();
    account.mark_keys_as_published();
    key
}

fn outbound(alice: &Account, bob: &mut Account) -> Session {
    let pre_key = pre_key(bob);
    alice.create_outbound_hybrid_session(bob.curve25519_key(), &pre_key).unwrap()
}

fn accept(bob: &mut Account, alice: Curve25519PublicKey, message: &OlmMessage) -> Session {
    assert_let!(OlmMessage::PreKey(message) = message);
    let InboundCreationResult { session, .. } =
        bob.create_inbound_session(V3, alice, message).unwrap();
    session
}

/// Two sessions where each side has received a message.
fn pair() -> (Session, Session) {
    let alice = Account::new();
    let mut bob = Account::new();
    let mut alice_session = outbound(&alice, &mut bob);
    let first = alice_session.encrypt("hello").unwrap();
    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    let reply = bob_session.encrypt("hi").unwrap();
    assert_eq!(alice_session.decrypt(&reply).unwrap(), b"hi");
    (alice_session, bob_session)
}

/// Send the message through its wire format.
fn over_the_wire(message: &OlmMessage) -> OlmMessage {
    let (message_type, bytes) = message.to_parts();
    let decoded = OlmMessage::from_parts(message_type, &bytes).unwrap();
    assert_eq!(&decoded, message);
    decoded
}

fn restore(session: &Session) -> Session {
    let key = [7u8; 32];
    let encrypted = session.pickle().encrypt(&key);
    SessionPickle::from_encrypted(&encrypted, &key).unwrap().into()
}

fn state(session: &Session) -> String {
    serde_json::to_string(&session.pickle()).unwrap()
}

#[test]
fn conversation() {
    let alice = Account::new();
    let mut bob = Account::new();
    let mut alice_session = outbound(&alice, &mut bob);
    assert!(alice_session.is_post_quantum());
    assert_eq!(alice_session.session_config().version(), 3);

    let first = over_the_wire(&alice_session.encrypt("one").unwrap());
    let second = over_the_wire(&alice_session.encrypt("two").unwrap());
    assert_matches!(second, OlmMessage::PreKey(_));

    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    assert_eq!(alice_session.session_id(), bob_session.session_id());
    assert_eq!(bob_session.decrypt(&second).unwrap(), b"two");

    for i in 0..20 {
        let text = format!("reply {i}");
        let message = over_the_wire(&bob_session.encrypt(&text).unwrap());
        assert_matches!(message, OlmMessage::Normal(_));
        assert_eq!(alice_session.decrypt(&message).unwrap(), text.as_bytes());

        let text = format!("answer {i}");
        let message = over_the_wire(&alice_session.encrypt(&text).unwrap());
        assert_matches!(message, OlmMessage::Normal(_));
        assert_eq!(bob_session.decrypt(&message).unwrap(), text.as_bytes());
    }
}

#[test]
fn every_message_offers_a_kem_key_and_only_the_first_chain_lacks_a_ciphertext() {
    let (mut alice, mut bob) = pair();

    for _ in 0..3 {
        let first = alice.encrypt("a").unwrap();
        let second = alice.encrypt("b").unwrap();
        assert_let!(OlmMessage::Normal(first_inner) = &first);
        assert_let!(OlmMessage::Normal(second_inner) = &second);
        let header = first_inner.kem.as_ref().unwrap();
        assert!(header.ciphertext.is_some());
        assert!(Some(header) == second_inner.kem.as_ref(), "a chain has one header");
        bob.decrypt(&first).unwrap();

        let reply = bob.encrypt("c").unwrap();
        assert_let!(OlmMessage::Normal(reply_inner) = &reply);
        let reply_header = reply_inner.kem.as_ref().unwrap();
        assert!(reply_header.ratchet_key != header.ratchet_key, "each chain has a new key");
        alice.decrypt(&reply).unwrap();
    }
}

#[test]
fn fallback_key_can_start_several_sessions() {
    let mut bob = Account::new();
    bob.generate_fallback_key();
    let key = bob.hybrid_fallback_key().into_values().next().unwrap();
    bob.mark_keys_as_published();
    assert!(bob.hybrid_fallback_key().is_empty());

    for _ in 0..2 {
        let alice = Account::new();
        let mut session = alice.create_outbound_hybrid_session(bob.curve25519_key(), &key).unwrap();
        accept(&mut bob, alice.curve25519_key(), &session.encrypt("hi").unwrap());
    }
}

#[test]
fn one_time_key_works_once() {
    let alice = Account::new();
    let mut bob = Account::new();
    let first = outbound(&alice, &mut bob).encrypt("hi").unwrap();
    accept(&mut bob, alice.curve25519_key(), &first);

    assert_let!(OlmMessage::PreKey(first) = first);
    assert_matches!(
        bob.create_inbound_session(V3, alice.curve25519_key(), &first),
        Err(SessionCreationError::MissingOneTimeKey(_))
    );
}

#[test]
fn lost_repeated_and_reordered_messages() {
    let (mut alice, mut bob) = pair();

    let mut old: Vec<_> = (0..5).map(|i| alice.encrypt(format!("old {i}")).unwrap()).collect();
    assert_eq!(bob.decrypt(&old[4]).unwrap(), b"old 4");
    alice.decrypt(&bob.encrypt("next chain").unwrap()).unwrap();
    // old[2] never arrives.
    old.remove(2);

    let new: Vec<_> = (0..3).map(|i| alice.encrypt(format!("new {i}")).unwrap()).collect();
    assert_eq!(bob.decrypt(&new[2]).unwrap(), b"new 2");
    assert_eq!(bob.decrypt(&old[1]).unwrap(), b"old 1");
    assert_eq!(bob.decrypt(&new[0]).unwrap(), b"new 0");
    assert_eq!(bob.decrypt(&old[0]).unwrap(), b"old 0");

    let before = state(&bob);
    assert_matches!(bob.decrypt(&new[0]), Err(DecryptionError::MissingMessageKey(0)));
    assert_eq!(state(&bob), before);
}

#[test]
fn both_sides_start_a_session_at_once() {
    let mut alice = Account::new();
    let mut bob = Account::new();
    let mut alice_out = outbound(&alice, &mut bob);
    let mut bob_out = outbound(&bob, &mut alice);

    let to_bob = alice_out.encrypt("a").unwrap();
    let to_alice = bob_out.encrypt("b").unwrap();
    let mut bob_in = accept(&mut bob, alice.curve25519_key(), &to_bob);
    let mut alice_in = accept(&mut alice, bob.curve25519_key(), &to_alice);

    bob_out.decrypt(&alice_in.encrypt("c").unwrap()).unwrap();
    alice_out.decrypt(&bob_in.encrypt("d").unwrap()).unwrap();
}

#[test]
fn restoring_works_in_every_state() {
    let alice_account = Account::new();
    let mut bob_account = Account::new();
    let pre_key = pre_key(&mut bob_account);

    let key = [9u8; 32];
    let pickle = bob_account.pickle().encrypt(&key);
    let mut bob_account =
        Account::from_pickle(AccountPickle::from_encrypted(&pickle, &key).unwrap());

    let session = alice_account
        .create_outbound_hybrid_session(bob_account.curve25519_key(), &pre_key)
        .unwrap();
    let mut alice = restore(&session);
    alice.encrypt("lost").unwrap();
    let mut alice = restore(&alice);

    let first = alice.encrypt("first").unwrap();
    let bob = accept(&mut bob_account, alice_account.curve25519_key(), &first);
    let mut bob = restore(&bob);

    for _ in 0..4 {
        let message = bob.encrypt("x").unwrap();
        bob = restore(&bob);
        alice.decrypt(&message).unwrap();
        alice = restore(&alice);
        let message = alice.encrypt("y").unwrap();
        alice = restore(&alice);
        bob.decrypt(&message).unwrap();
        bob = restore(&bob);
        assert!(alice.is_post_quantum() && bob.is_post_quantum());
    }
}

#[test]
fn no_downgrade_when_creating_sessions() {
    let alice = Account::new();
    let mut bob = Account::new();
    let hybrid = pre_key(&mut bob);
    let identity_key = bob.curve25519_key();

    // Asking for version 3 with only a Curve25519 key doesn't quietly give
    // something weaker.
    assert_matches!(
        alice.create_outbound_session(V3, identity_key, hybrid.curve25519),
        Err(SessionCreationError::MissingKemKey)
    );

    // Somebody uses only the Curve25519 half of a published key.
    let mut classical = alice
        .create_outbound_session(SessionConfig::version_1(), identity_key, hybrid.curve25519)
        .unwrap();
    assert_let!(OlmMessage::PreKey(message) = classical.encrypt("hi").unwrap());
    assert_matches!(
        bob.create_inbound_session(V3, alice.curve25519_key(), &message),
        Err(SessionCreationError::MismatchedSessionConfig { .. })
    );

    // And the other way around.
    let mut session = alice.create_outbound_hybrid_session(identity_key, &hybrid).unwrap();
    assert_let!(OlmMessage::PreKey(message) = session.encrypt("hi").unwrap());
    assert_matches!(
        bob.create_inbound_session(SessionConfig::version_1(), alice.curve25519_key(), &message),
        Err(SessionCreationError::MismatchedSessionConfig { .. })
    );
    assert!(bob.create_inbound_session(V3, alice.curve25519_key(), &message).is_ok());
}

#[test]
fn sessions_refuse_messages_of_other_versions() {
    let (_, mut hybrid) = pair();

    let alice = Account::new();
    let mut bob = Account::new();
    let otk = pre_key(&mut bob).curve25519;
    let config = SessionConfig::version_1();
    let mut classical = alice.create_outbound_session(config, bob.curve25519_key(), otk).unwrap();
    let message = classical.encrypt("hi").unwrap();

    let before = state(&hybrid);
    assert_matches!(hybrid.decrypt(&message), Err(DecryptionError::MismatchedVersion(3)));
    assert_eq!(state(&hybrid), before);

    let message = hybrid.encrypt("hi").unwrap();
    assert_matches!(classical.decrypt(&message), Err(DecryptionError::MismatchedVersion(5)));
}

#[test]
fn swapping_either_half_of_the_pre_key_is_noticed() {
    let alice = Account::new();
    let mut bob = Account::new();
    let good = pre_key(&mut bob);
    let other = pre_key(&mut bob);
    let mixed = HybridPreKey { curve25519: good.curve25519, ml_kem: other.ml_kem };

    let mut session = alice.create_outbound_hybrid_session(bob.curve25519_key(), &mixed).unwrap();
    assert_let!(OlmMessage::PreKey(message) = session.encrypt("hi").unwrap());
    assert_matches!(
        bob.create_inbound_session(V3, alice.curve25519_key(), &message),
        Err(SessionCreationError::Decryption(DecryptionError::InvalidMAC(_)))
    );

    // The failed attempt didn't use up the real key.
    let mut session = alice.create_outbound_hybrid_session(bob.curve25519_key(), &good).unwrap();
    accept(&mut bob, alice.curve25519_key(), &session.encrypt("hi").unwrap());
}

#[test]
fn an_unknown_ratchet_key_leaves_an_inactive_session_alone() {
    let alice = Account::new();
    let mut bob = Account::new();
    let first = outbound(&alice, &mut bob).encrypt("hi").unwrap();
    // Bob hasn't replied, so nobody can have made a new chain for him.
    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    let (mut stranger, _) = pair();

    let before = state(&bob_session);
    assert_matches!(
        bob_session.decrypt(&stranger.encrypt("x").unwrap()),
        Err(DecryptionError::UnexpectedRatchetKey)
    );
    assert_eq!(state(&bob_session), before);
}

#[test]
fn a_new_chain_without_a_kem_ciphertext_is_refused() {
    let (mut alice, mut bob) = pair();
    let mut message = alice.encrypt("x").unwrap();
    if let OlmMessage::Normal(inner) = &mut message {
        inner.kem.as_mut().unwrap().ciphertext = None;
    }
    let before = state(&bob);
    // Bob is active, so this would be a new chain for him.
    bob.encrypt("still on my chain").unwrap();
    let after_encrypt = state(&bob);
    assert_ne!(before, after_encrypt);
    assert_matches!(bob.decrypt(&message), Err(DecryptionError::MissingKemCiphertext));
    assert_eq!(state(&bob), after_encrypt);
}

#[test]
fn other_encodings_of_a_message_are_refused() {
    let (mut alice, _) = pair();
    let (message_type, mut bytes) = alice.encrypt("x").unwrap().to_parts();
    // An unknown protobuf field, right in front of the MAC.
    let at = bytes.len() - 32;
    bytes.splice(at..at, [0x38, 0x01]);
    assert_matches!(
        OlmMessage::from_parts(message_type, &bytes),
        Err(DecodeError::NonCanonicalEncoding)
    );

    let alice = Account::new();
    let mut bob = Account::new();
    let (message_type, mut bytes) = outbound(&alice, &mut bob).encrypt("x").unwrap().to_parts();
    bytes.extend([0x38, 0x01]);
    assert_matches!(
        OlmMessage::from_parts(message_type, &bytes),
        Err(DecodeError::NonCanonicalEncoding)
    );
}

/// Both layers of a first message name the same version, and one that exists.
#[test]
fn a_first_message_with_another_version_is_refused() {
    let alice = Account::new();
    let mut bob = Account::new();
    let (message_type, bytes) = outbound(&alice, &mut bob).encrypt("x").unwrap().to_parts();
    assert_eq!(bytes[0], 5);

    for version in [0, 3, 6] {
        let mut other = bytes.clone();
        other[0] = version;
        assert_matches!(
            OlmMessage::from_parts(message_type, &other),
            Err(DecodeError::InvalidVersion(..))
        );
    }
}

/// An account that was put back from a copy doesn't know the last numbers it gave.
#[test]
fn one_time_keys_can_go_on_with_a_later_number() {
    let alice = Account::new();
    let mut bob = Account::new();
    bob.generate_one_time_keys(1);
    let waiting = bob.hybrid_one_time_keys().into_values().next().unwrap();
    let mut session = alice.create_outbound_hybrid_session(bob.curve25519_key(), &waiting).unwrap();
    let to_waiting = session.encrypt("x").unwrap();

    bob.number_one_time_keys_from(1 << 40);
    assert!(bob.hybrid_one_time_keys().is_empty());
    bob.generate_one_time_keys(2);
    let mut ids: Vec<_> = bob.one_time_keys().into_keys().collect();
    ids.sort();
    assert_eq!(ids, [KeyId(1 << 40), KeyId((1 << 40) + 1)]);
    // Never back.
    bob.mark_keys_as_published();
    bob.number_one_time_keys_from(5);
    bob.generate_one_time_keys(1);
    assert!(bob.one_time_keys().contains_key(&KeyId((1 << 40) + 2)));
    // Someone may have got the one from before.
    accept(&mut bob, alice.curve25519_key(), &to_waiting);
}

#[test]
fn sizes() {
    let alice = Account::new();
    let mut bob = Account::new();
    let mut alice_session = outbound(&alice, &mut bob);
    let first = alice_session.encrypt("").unwrap();
    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    let normal = bob_session.encrypt("").unwrap();

    // docs/DESIGN.md quotes these.
    assert_eq!(first.to_parts().1.len(), 2951);
    assert_eq!(normal.to_parts().1.len(), 2365);
}

#[test]
fn classical_keys_are_untouched() {
    // The keys an upstream client would see and publish stay the same ones.
    let mut account = Account::new();
    account.generate_one_time_keys(5);
    let hybrid = account.hybrid_one_time_keys();
    assert_eq!(hybrid.len(), 5);
    for (key_id, key) in account.one_time_keys() {
        assert_eq!(hybrid[&key_id].curve25519, key);
    }
    let _: Ed25519PublicKey = account.ed25519_key();
}

const VECTORS: &str = include_str!("testdata/olm_v3_vectors.json");

/// Write a new set of vectors, needed only if the protocol changes. Check them
/// with `contrib/check_olm_v3_vectors.py`, which implements the protocol a
/// second time.
#[test]
#[ignore = "overwrites the vectors"]
fn write_vectors() {
    let alice = Account::new();
    let mut bob = Account::new();
    let pre_key = pre_key(&mut bob);
    let bob_account = bob.pickle();
    let mut alice_session =
        alice.create_outbound_hybrid_session(bob.curve25519_key(), &pre_key).unwrap();
    let first = alice_session.encrypt("first message").unwrap();
    let second = alice_session.encrypt("second message").unwrap();
    let alice_state = alice_session.pickle();
    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    bob_session.decrypt(&second).unwrap();
    let reply = bob_session.encrypt("the reply").unwrap();
    let bob_state = bob_session.pickle();
    alice_session.decrypt(&reply).unwrap();
    let answer = alice_session.encrypt("the answer").unwrap();

    let vectors = serde_json::json!({
        "bob_account": bob_account,
        "alice_session_after_second": alice_state,
        "bob_session_after_reply": bob_state,
        "session_id": bob_session.session_id(),
        "messages": {
            "first": first, "second": second, "reply": reply, "answer": answer
        },
    });
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/olm/testdata/olm_v3_vectors.json");
    std::fs::write(path, serde_json::to_string_pretty(&vectors).unwrap()).unwrap();
}

/// The wire format and the derivations haven't changed.
#[test]
fn fixed_vectors() {
    let mut vectors: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
    let mut message = |name: &str| -> OlmMessage {
        serde_json::from_value(vectors["messages"][name].take()).unwrap()
    };
    let (first, second) = (message("first"), message("second"));
    let (reply, answer) = (message("reply"), message("answer"));
    let account: AccountPickle = serde_json::from_value(vectors["bob_account"].take()).unwrap();
    let alice: SessionPickle =
        serde_json::from_value(vectors["alice_session_after_second"].take()).unwrap();
    let bob_later: SessionPickle =
        serde_json::from_value(vectors["bob_session_after_reply"].take()).unwrap();

    assert_let!(OlmMessage::PreKey(pre_key_message) = &first);
    let mut account = Account::from_pickle(account);
    let mut bob = accept(&mut account, pre_key_message.identity_key(), &first);
    assert_eq!(bob.session_id(), vectors["session_id"].as_str().unwrap());
    assert_eq!(bob.decrypt(&second).unwrap(), b"second message");

    let mut alice = Session::from(alice);
    assert_eq!(alice.decrypt(&reply).unwrap(), b"the reply");
    assert_eq!(Session::from(bob_later).decrypt(&answer).unwrap(), b"the answer");
}

/// Keys around a pre-key message that belong to somebody else don't go
/// through, even if the message inside is for this session.
#[test]
fn the_outer_part_of_a_pre_key_message_belongs_to_the_session() {
    let alice = Account::new();
    let mut bob = Account::new();
    let mut session = outbound(&alice, &mut bob);
    let first = session.encrypt("one").unwrap();
    let second = session.encrypt("two").unwrap();
    let mut bob_session = accept(&mut bob, alice.curve25519_key(), &first);
    assert_let!(OlmMessage::PreKey(second) = second);
    let mut carol = Account::new();
    assert_let!(OlmMessage::PreKey(other) = outbound(&alice, &mut carol).encrypt("x").unwrap());

    let before = state(&bob_session);
    for changed in 0..4 {
        let mut message = second.clone();
        match changed {
            0 => message.session_keys.identity_key = carol.curve25519_key(),
            1 => message.session_keys.base_key = other.session_keys.base_key,
            2 => message.session_keys.one_time_key = other.session_keys.one_time_key,
            _ => message.kem_ciphertext = other.kem_ciphertext.clone(),
        }
        let message = OlmMessage::PreKey(PreKeyMessage::from_bytes(&message.to_bytes()).unwrap());
        assert_matches!(bob_session.decrypt(&message), Err(DecryptionError::MismatchedSessionKeys));
        assert_eq!(state(&bob_session), before);
    }
    assert_eq!(bob_session.decrypt(&OlmMessage::PreKey(second)).unwrap(), b"two");
}

/// Changes every byte of a message, one after the other. `open` says whether
/// the changed message was taken.
fn change_every_byte(message: &OlmMessage, mut open: impl FnMut(&OlmMessage) -> bool) {
    let (message_type, bytes) = message.to_parts();
    for at in 0..bytes.len() {
        let mut changed = bytes.clone();
        changed[at] ^= 1 << (at % 8);
        if let Ok(changed) = OlmMessage::from_parts(message_type, &changed) {
            assert!(!open(&changed), "a message with a changed byte {at} was taken");
        }
    }
}

#[test]
fn every_changed_byte_is_noticed() {
    let (mut alice, mut bob) = pair();
    // The first message starts a new chain for Bob, the second one goes on with it.
    for text in ["new chain", "known chain"] {
        let message = alice.encrypt(text).unwrap();
        let before = state(&bob);
        change_every_byte(&message, |changed| bob.decrypt(changed).is_ok());
        assert_eq!(state(&bob), before);
        assert_eq!(bob.decrypt(&message).unwrap(), text.as_bytes());
    }

    let alice = Account::new();
    let mut bob = Account::new();
    let message = outbound(&alice, &mut bob).encrypt("hello").unwrap();
    change_every_byte(&message, |changed| {
        assert_let!(OlmMessage::PreKey(changed) = changed);
        bob.create_inbound_session(V3, changed.identity_key(), changed).is_ok()
    });
    // None of them used up the one-time key.
    accept(&mut bob, alice.curve25519_key(), &message);
}

/// Keys of group chats go to a device that may not answer for weeks.
#[test]
fn a_long_run_in_one_direction() {
    let (mut alice, mut bob) = pair();
    for i in 0..2_500 {
        let message = alice.encrypt(format!("message {i}")).unwrap();
        // Some get lost on the way.
        if i % 7 != 3 {
            assert_eq!(bob.decrypt(&message).unwrap(), format!("message {i}").as_bytes());
        }
    }

    // A gap of 2,000 is the most that's taken.
    let messages: Vec<_> = (0..2_002).map(|_| alice.encrypt("far ahead").unwrap()).collect();
    assert_matches!(
        bob.decrypt(&messages[2_001]),
        Err(DecryptionError::TooBigMessageGap(2_001, 2_000))
    );
    assert_eq!(bob.decrypt(&messages[2_000]).unwrap(), b"far ahead");
    alice.decrypt(&bob.encrypt("still here").unwrap()).unwrap();
}

/// Writes down a random conversation with all secrets, for
/// `contrib/check_olm_v3_conversation.py` to go through a second time.
#[test]
#[ignore = "writes to the file that OLM_V3_CONVERSATION names"]
fn write_conversation() {
    let mut runner = TestRunner::default();
    let mut roll = |sides: usize| (0..sides).new_tree(&mut runner).unwrap().current();

    let alice_account = Account::new();
    let mut bob_account = Account::new();
    let mut alice = outbound(&alice_account, &mut bob_account);
    let bob_before = bob_account.pickle();
    let mut to_bob: Vec<_> = (0..3).map(|i| alice.encrypt(format!("first {i}")).unwrap()).collect();
    // The second one arrives first.
    let message = to_bob.remove(1);
    let mut bob = accept(&mut bob_account, alice_account.curve25519_key(), &message);
    let mut received = vec![serde_json::json!({
        "text": "first 1", "message": message, "account": bob_before
    })];

    let mut queues = [
        Vec::new(),
        to_bob.into_iter().zip([0, 2]).map(|(m, i)| (format!("first {i}"), m)).collect(),
    ];
    // Messages can pile up by chance, and then new keys are rare.
    let mut chains = std::collections::BTreeSet::new();
    for i in 0.. {
        if i >= 600 && chains.len() > 25 {
            break;
        }
        let side = roll(2);
        if roll(2) == 0 {
            let text = format!("message {i}");
            let sender = if side == 0 { &mut bob } else { &mut alice };
            let message = sender.encrypt(&text).unwrap();
            queues[side].push((text, message));
        } else if !queues[side].is_empty() {
            let at = if roll(3) == 0 { roll(queues[side].len()) } else { 0 };
            let (text, message) = queues[side].remove(at);
            let receiver = if side == 0 { &mut alice } else { &mut bob };
            let before = receiver.pickle();
            // A message whose chain is gone after a long time isn't of interest here.
            if receiver.decrypt(&message).is_ok() {
                if let OlmMessage::Normal(message) = &message {
                    chains.insert(message.ratchet_key().to_base64());
                }
                received.push(
                    serde_json::json!({ "text": text, "message": message, "session": before }),
                );
            }
        }
    }

    let path = std::env::var("OLM_V3_CONVERSATION").unwrap();
    std::fs::write(path, serde_json::to_string(&received).unwrap()).unwrap();
}

/// One step of a random conversation.
#[derive(Debug, Clone)]
enum Step {
    Send { from_alice: bool },
    Deliver { to_alice: bool, pick: prop::sample::Index },
    Drop { to_alice: bool, pick: prop::sample::Index },
    Restore { alice: bool },
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => any::<bool>().prop_map(|from_alice| Step::Send { from_alice }),
        5 => (any::<bool>(), any::<prop::sample::Index>())
            .prop_map(|(to_alice, pick)| Step::Deliver { to_alice, pick }),
        1 => (any::<bool>(), any::<prop::sample::Index>())
            .prop_map(|(to_alice, pick)| Step::Drop { to_alice, pick }),
        1 => any::<bool>().prop_map(|alice| Step::Restore { alice }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the order, losses and restarts: a message decrypts to what was
    /// sent, or its chain has been dropped for being too old.
    #[test]
    fn random_conversations(steps in prop::collection::vec(step(), 1..60)) {
        let (mut alice, mut bob) = pair();
        let mut queues: [Vec<(String, OlmMessage)>; 2] = [Vec::new(), Vec::new()];

        for (i, step) in steps.into_iter().enumerate() {
            match step {
                Step::Send { from_alice } => {
                    let text = format!("message {i}");
                    let session = if from_alice { &mut alice } else { &mut bob };
                    let message = session.encrypt(&text).unwrap();
                    queues[usize::from(from_alice)].push((text, message));
                }
                Step::Deliver { to_alice, pick } => {
                    let queue = &mut queues[usize::from(!to_alice)];
                    if queue.is_empty() { continue }
                    let (text, message) = queue.remove(pick.index(queue.len()));
                    let session = if to_alice { &mut alice } else { &mut bob };
                    match session.decrypt(&message) {
                        Ok(plaintext) => prop_assert_eq!(plaintext, text.into_bytes()),
                        // Only five receiving chains are kept, as in upstream.
                        Err(DecryptionError::UnexpectedRatchetKey
                            | DecryptionError::InvalidMAC(_)) => (),
                        Err(e) => prop_assert!(false, "unexpected error {e}"),
                    }
                }
                Step::Drop { to_alice, pick } => {
                    let queue = &mut queues[usize::from(!to_alice)];
                    if !queue.is_empty() { queue.remove(pick.index(queue.len())); }
                }
                Step::Restore { alice: true } => alice = restore(&alice),
                Step::Restore { alice: false } => bob = restore(&bob),
            }
        }

        // The sessions still work both ways afterwards.
        for _ in 0..2 {
            let message = alice.encrypt("end").unwrap();
            prop_assert_eq!(bob.decrypt(&message).unwrap(), b"end".to_vec());
            let message = bob.encrypt("end").unwrap();
            prop_assert_eq!(alice.decrypt(&message).unwrap(), b"end".to_vec());
        }
    }

    /// Any changed bit anywhere in a normal message is noticed, and noticing
    /// it changes nothing.
    #[test]
    fn tampered_messages(at in any::<prop::sample::Index>(), bit in 0..8u32) {
        let (mut alice, mut bob) = pair();
        let message = alice.encrypt("a perfectly fine message").unwrap();
        let (message_type, mut bytes) = message.to_parts();
        let at = at.index(bytes.len());
        bytes[at] ^= 1 << bit;

        let before = state(&bob);
        if let Ok(tampered) = OlmMessage::from_parts(message_type, &bytes) {
            prop_assert!(bob.decrypt(&tampered).is_err());
        }
        prop_assert_eq!(state(&bob), before);
        prop_assert!(bob.decrypt(&message).is_ok());
    }

    /// The same for pre-key messages.
    #[test]
    fn tampered_pre_key_messages(at in any::<prop::sample::Index>(), bit in 0..8u32) {
        let alice = Account::new();
        let mut bob = Account::new();
        let message = outbound(&alice, &mut bob).encrypt("hello").unwrap();
        let (_, mut bytes) = message.to_parts();
        let at = at.index(bytes.len());
        bytes[at] ^= 1 << bit;

        if let Ok(tampered) = PreKeyMessage::from_bytes(&bytes) {
            // Take the identity key from the message, as if the attacker had
            // changed the event around it too.
            let identity_key = tampered.identity_key();
            prop_assert!(bob.create_inbound_session(V3, identity_key, &tampered).is_err());
        }
        accept(&mut bob, alice.curve25519_key(), &message);
    }

    /// Decoding never panics.
    #[test]
    fn decoding_garbage(mut bytes in prop::collection::vec(any::<u8>(), 0..6000)) {
        if let Some(version) = bytes.first_mut() { *version = 5; }
        let _ = OlmMessage::from_parts(0, &bytes);
        let _ = OlmMessage::from_parts(1, &bytes);
    }
}
