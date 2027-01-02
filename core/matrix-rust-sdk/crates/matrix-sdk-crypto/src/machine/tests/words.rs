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

//! Tests for what someone says about a room.

use matrix_sdk_test::async_test;
use ruma::{UserId, device_id, room_id, user_id};

use super::deletions::{alice, bob, device, show};
use crate::{OlmMachine, olm::PrivateCrossSigningIdentity};

#[async_test]
async fn test_only_the_person_can_sign_their_words() {
    let (room, words) = (room_id!("!room:localhost"), r#"{"in":{"@carol:localhost":1}}"#);
    let machine = OlmMachine::new(alice(), device_id!("ALICE")).await;
    let bobs = OlmMachine::new(bob(), device_id!("BOB")).await;
    assert!(bobs.sign_words(room, words).await.is_none(), "it isn't approved yet");
    bobs.bootstrap_cross_signing(true).await.unwrap();
    let bobs_identity = bobs.inner.user_identity.lock().await.clone();
    let signature = bobs.sign_words(room, words).await.unwrap();

    let theirs = async |user: &UserId, room, words: &str, signature: &str| {
        machine.are_words_of(user, room, words, signature).await
    };
    assert!(!theirs(bob(), room, words, &signature).await, "nobody knows Bob yet");
    // Without a certificate nobody knows Bob's ML-DSA key.
    show(&machine, &bobs_identity, &[device(&bobs_identity, device_id!("BOB"), false).await]).await;
    assert!(!theirs(bob(), room, words, &signature).await);
    show(&machine, &bobs_identity, &[device(&bobs_identity, device_id!("BOB"), true).await]).await;
    assert!(theirs(bob(), room, words, &signature).await);
    assert!(bobs.are_words_of(bob(), room, words, &signature).await, "Bob knows it himself");

    // They're about this room, and from this person.
    assert!(!theirs(bob(), room, &words.replace("carol", "eve"), &signature).await);
    assert!(!theirs(bob(), room_id!("!other:localhost"), words, &signature).await);
    assert!(!theirs(alice(), room, words, &signature).await);
    let carol = PrivateCrossSigningIdentity::new(user_id!("@carol:localhost").to_owned());
    show(&machine, &carol, &[device(&carol, device_id!("CAROL"), true).await]).await;
    assert!(!theirs(carol.user_id(), room, words, &signature).await);
    for wrong in ["", "AQ", &signature[4..], &signature[..signature.len() - 4]] {
        assert!(!theirs(bob(), room, words, wrong).await);
    }

    // The server invents another identity for Bob and signs with that.
    let invented = OlmMachine::new(bob(), device_id!("SERVER")).await;
    invented.bootstrap_cross_signing(true).await.unwrap();
    let invented_identity = invented.inner.user_identity.lock().await.clone();
    let forged = invented.sign_words(room, words).await.unwrap();
    assert!(!theirs(bob(), room, words, &forged).await);
    show(
        &machine,
        &invented_identity,
        &[device(&invented_identity, device_id!("SERVER"), true).await],
    )
    .await;
    assert!(!theirs(bob(), room, words, &forged).await);
    assert!(!theirs(bob(), room, words, &signature).await, "Bob has to be looked at first");
    // A new device of Bob's doesn't know yet who Bob is.
    let new = OlmMachine::new(bob(), device_id!("NEW")).await;
    let server = device(&invented_identity, device_id!("SERVER"), true).await;
    show(&new, &invented_identity, &[server]).await;
    assert!(new.get_identity(bob(), None).await.unwrap().is_some());
    assert!(!new.are_words_of(bob(), room, words, &forged).await);
}
