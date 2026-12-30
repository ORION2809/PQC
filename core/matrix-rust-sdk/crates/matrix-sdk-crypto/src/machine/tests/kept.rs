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

//! What other people can make this device keep.

use matrix_sdk_test::async_test;
use ruma::{events::AnyToDeviceEvent, room_id, serde::Raw};
use serde_json::{Value, json};

use super::signed_sessions::{Person, alice, bob};
use crate::store::CryptoStore;

fn refusal(session: &str, more: Value) -> Raw<AnyToDeviceEvent> {
    let mut content = json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        "code": "m.blacklisted",
        "room_id": "!room:localhost",
        "sender_key": "9n7mdWKOjr9c4NTlG6zV8dbFtNK79q9vZADoh7nMUwA",
        "session_id": session,
    });
    content.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let event = json!({ "sender": alice(), "type": "m.room_key.withheld", "content": content });
    Raw::new(&event).unwrap().cast_unchecked()
}

/// Anybody can send one, without a room that they share, and nothing shows it.
#[async_test]
async fn test_a_refused_key_leaves_little_behind() {
    let bob = Person::new(bob()).await;
    let left = async |session: &str| {
        bob.store.get_withheld_info(room_id!("!room:localhost"), session).await.unwrap()
    };
    let long = "x".repeat(60_000);

    bob.sync(vec![refusal("one", json!({ "reason": long, "org.example.more": long }))]).await;
    let kept = left("one").await.unwrap();
    assert_eq!(kept.sender, alice());
    assert!(serde_json::to_string(&kept).unwrap().len() < 500);

    bob.sync(vec![refusal(&long, json!({})), refusal("two", json!({ "from_device": long }))]).await;
    assert!(left(&long).await.is_none());
    assert!(left("two").await.is_none());

    let names: Vec<_> = (0..600).map(|n| format!("session {n}")).collect();
    bob.sync(names.iter().map(|name| refusal(name, json!({}))).collect()).await;
    let mut all = 0;
    for name in &names {
        all += usize::from(left(name).await.is_some());
    }
    assert_eq!(all, 499, "one came before");
}

#[async_test]
async fn test_only_so_many_sessions_with_a_device_are_kept() {
    let (alice, bob) = (Person::new(alice()).await, Person::new(bob()).await);
    alice.show_to(&bob, true).await;
    bob.show_to(&alice, true).await;

    let hello = async || alice.write(&bob, "org.example.hello", json!({})).await;
    for _ in 0..55 {
        let key = bob.machine.identity_keys().curve25519.to_base64();
        let old = alice.machine.store().get_sessions(&key).await.unwrap().unwrap();
        old.lock().await.clear();
        assert!(bob.read(hello().await).await.is_some());
    }
    assert_eq!(bob.sessions_with(&alice).await.len(), 50);
    let key = alice.machine.identity_keys().curve25519.to_base64();
    assert_eq!(bob.store.get_sessions(&key).await.unwrap().unwrap().len(), 50);
    // The one in use isn't among those that went.
    assert!(bob.read(hello().await).await.is_some());
    assert_eq!(bob.sessions_with(&alice).await.len(), 50);
}
