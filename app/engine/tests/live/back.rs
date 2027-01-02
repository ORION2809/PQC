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

    let mut alice = alice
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
    // And she hears of it, since somebody else can have the other copy. It's looked at now and then.
    let heard = async {
        while !alice
            .events
            .recv()
            .await
            .is_ok_and(|event| event.event == "account.went_back")
        {}
    };
    let heard = tokio::time::timeout(Duration::from_secs(150), heard).await;
    heard.expect("it's said that the app was put back");
}

/// Somebody copied the folder and the key to it, and goes on with that on a second machine. Both renew the same
/// sign-in, and only one of them can.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_copies_only_the_one_with_the_password_stays() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    alice.says(&room, "only here").await;
    let passcode = json!({ "passcode": "2718281" });
    alice.run("app.set_passcode", passcode.clone()).await;
    // Whoever holds the open app for a moment lets nobody on the way read along from then on.
    let along = alice
        .engine
        .dispatch("app.let_read_along", json!({ "on": true }))
        .await;
    assert_eq!(along.unwrap_err().code, "wrong_passcode");
    alice.run("app.lock", json!({})).await;
    let kept = tempfile::tempdir().unwrap();
    copy(alice._dir.path(), kept.path());
    let engine = Engine::new(kept.path(), alice.secret.clone()).unwrap();
    let twin = Device {
        events: engine.events(),
        engine,
        secret: alice.secret.clone(),
        _dir: kept,
    };
    twin.run("app.start", json!({})).await;
    for one in [&alice, &twin] {
        one.run("app.unlock", passcode.clone()).await;
        one.run("account.profile", json!({})).await;
    }
    // Their sessions run out, as they do every half an hour.
    between.set(|request| {
        let asks = ["/refresh", "/login", "/whoami", "/nacre", "/_nacre"];
        let goes_on = asks.iter().any(|one| request.contains(one));
        (!goes_on).then(|| ended(true)).flatten()
    });
    for one in [&alice, &twin] {
        let asks = one.engine.dispatch("account.profile", json!({}));
        let _ = tokio::time::timeout(Duration::from_secs(5), asks).await;
    }
    // Both have their own new one now, and the server takes only the last of them.
    between.set(|_| None);
    for one in [&alice, &twin] {
        let asks = one.engine.dispatch("account.profile", json!({}));
        let _ = tokio::time::timeout(Duration::from_secs(5), asks).await;
    }
    let is_out = async |one: &Device| {
        let state = one.run("app.state", json!({})).await;
        state["phase"] == "needs_password" && state["copied"] == true
    };
    let mut out = None;
    for _ in 0..60 {
        for (at, one) in [&alice, &twin].into_iter().enumerate() {
            if is_out(one).await {
                out = Some(at);
            }
        }
        if out.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Nobody removed it, so it keeps what it holds.
    let (owner, other) = match out.expect("one of them is out") {
        0 => (&alice, &twin),
        _ => (&twin, &alice),
    };
    let state = owner
        .run("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;
    assert_eq!(state["phase"], "ready");
    owner.sees(&room, "only here").await;
    // And from then on it's the only one. The other one may be waiting for news just then.
    for _ in 0..150 {
        if is_out(other).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(is_out(other).await, "the other copy is still in");
    owner.says(&room, "goes on").await;
    bob.sees(&room, "goes on").await;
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

/// Whoever can write into the folder takes a database away, and the app would begin as on its first day.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_without_one_of_its_databases_does_not_open() {
    let Some(server) = server() else { return };
    let (alice, ..) = register(&server, "alice").await;
    let passcode = json!({ "passcode": "2718281" });
    alice.run("app.set_passcode", passcode.clone()).await;
    // What is there is noted when it opens.
    for _ in 0..2 {
        alice.run("app.lock", json!({})).await;
        alice.run("app.unlock", passcode.clone()).await;
    }
    alice.run("app.lock", json!({})).await;
    let (kept, store) = (
        tempfile::tempdir().unwrap(),
        alice._dir.path().join("store"),
    );
    for name in ["matrix-sdk-state", "matrix-sdk-crypto"] {
        copy(&store, kept.path());
        for file in fs::read_dir(&store).unwrap() {
            let file = file.unwrap();
            if file.file_name().to_string_lossy().starts_with(name) {
                fs::remove_file(file.path()).unwrap();
            }
        }
        let refused = alice.engine.dispatch("app.unlock", passcode.clone()).await;
        assert_eq!(refused.unwrap_err().code, "damaged", "{name}");
        fs::remove_dir_all(&store).unwrap();
        copy(kept.path(), &store);
        alice.run("app.unlock", passcode.clone()).await;
        alice.run("app.lock", json!({})).await;
    }
}
