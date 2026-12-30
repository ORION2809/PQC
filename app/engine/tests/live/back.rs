//! An app whose folder is put back from a copy: a computer that was restored from its backup, for
//! example. The other people have gone on meanwhile, and it knows nothing of that.

use std::{fs, path::Path, time::Duration};

use nacre_engine::Engine;
use serde_json::{Value, json};

use crate::{Between, ByHand, Device, PASSWORD, chat, ended, register, server};

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for file in fs::read_dir(from).unwrap() {
        let file = file.unwrap();
        let to = to.join(file.file_name());
        if file.path().is_dir() {
            copy(&file.path(), &to);
        } else {
            fs::copy(file.path(), to).unwrap();
        }
    }
}

impl Device {
    /// What this device does in `meanwhile` is gone from its folder afterwards.
    async fn goes_back(self, meanwhile: impl AsyncFnOnce(&Self)) -> Self {
        let passcode = json!({ "passcode": "2718281" });
        self.run("app.set_passcode", passcode.clone()).await;
        self.run("app.lock", json!({})).await;
        let kept = tempfile::tempdir().unwrap();
        copy(self._dir.path(), kept.path());
        self.run("app.unlock", passcode.clone()).await;
        meanwhile(&self).await;
        self.run("app.lock", json!({})).await;

        let Self { engine, secret, .. } = self;
        drop(engine);
        let engine = Engine::new(kept.path(), secret.clone()).unwrap();
        let again = Self {
            events: engine.events(),
            engine,
            secret,
            _dir: kept,
        };
        again.run("app.start", json!({})).await;
        again.run("app.unlock", passcode).await;
        again
    }

    async fn says(&self, room: &str, text: &str) {
        self.run("timeline.send", json!({ "room": room, "text": text }))
            .await;
        self.sees(room, text).await;
    }
}

/// The server still takes its session, so nothing but its own later messages shows it.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_was_put_back_uses_no_key_twice() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    alice.says(&room, "before the copy").await;
    bob.sees(&room, "before the copy").await;

    let alice = alice
        .goes_back(async |alice| {
            alice.run("timeline.open", json!({ "room": room })).await;
            for text in ["later 1", "later 2", "later 3"] {
                alice.says(&room, text).await;
            }
            bob.sees(&room, "later 3").await;
        })
        .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    // Her own words from the lost time: she may not have their keys any more.
    alice
        .messages(&room, "her later messages", |items| {
            items
                .iter()
                .any(|item| item["kind"] == "undecryptable" || item["text"] == "later 3")
        })
        .await;
    for text in ["again 1", "again 2"] {
        alice.says(&room, text).await;
        bob.sees(&room, text).await;
    }
    bob.says(&room, "and back").await;
    alice.sees(&room, "and back").await;
}

/// An older copy, so that the password is asked for. The server has one-time keys that this copy
/// knows nothing about.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_was_put_back_gives_out_new_one_time_keys() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, _, _), (dave, _, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "dave")
    );
    let device = alice.run("app.state", json!({})).await["device_id"].clone();
    let device = device.as_str().unwrap().to_owned();
    chat(&alice, &bob, &bob_id).await;

    let hand = ByHand::new(&server, &bob_id).await;
    // The key that a stranger would get for this device now.
    let next_key = async || {
        let algorithm = "io.github.orion2809.signed_curve25519_mlkem1024_mldsa65";
        let keys = json!({ "one_time_keys": { &alice_id: { &device: algorithm } } });
        let answer = hand.ask("POST", "keys/claim", keys).await;
        let keys = answer["one_time_keys"][&alice_id][&device]
            .as_object()
            .cloned();
        let (name, key) = keys
            .and_then(|keys| keys.into_iter().next())
            .expect("a key");
        (name, key["fallback"] == true)
    };

    let mut seen = Vec::new();
    let mut alice = alice
        .goes_back(async |alice| {
            let room = chat(&carol, alice, &alice_id).await;
            carol.says(&room, "hello").await;
            alice.sees(&room, "hello").await;
            // One of those that are made in place of the ones that are used up.
            tokio::time::sleep(Duration::from_secs(3)).await;
            for _ in 0..5 {
                seen.push(next_key().await.0);
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            between.set(|request| {
                (!request.ends_with("/login"))
                    .then(|| ended(true))
                    .flatten()
            });
        })
        .await;
    alice
        .event("app.state", |state: &Value| {
            state["phase"] == "needs_password"
        })
        .await;
    between.set(|_| None);
    alice
        .run("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;

    // The server has none of the old ones any more, and it took the new ones.
    tokio::time::sleep(Duration::from_secs(5)).await;
    // On a busy computer they take longer.
    for _ in 0..25 {
        let (name, is_fallback) = next_key().await;
        assert!(!name.contains(":AAAAAAAA"), "{name} is an old one");
        if !is_fallback {
            seen.push(name);
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    for _ in 0..20 {
        let (name, is_fallback) = next_key().await;
        assert!(!is_fallback, "the server has no fresh ones");
        // The old numbers were small, and they are written with eleven letters.
        assert!(!name.contains(":AAAAAAAA"), "{name} is an old one");
        assert!(!seen.contains(&name), "{name} twice");
        seen.push(name);
    }
    let room = chat(&dave, &alice, &alice_id).await;
    dave.says(&room, "hello from someone new").await;
    alice.sees(&room, "hello from someone new").await;
}
