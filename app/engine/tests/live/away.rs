//! A device that was away for longer than the server keeps messages. What was deleted meanwhile, the
//! server doesn't tell it any more, but the person's other devices do.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use matrix_sdk::SqliteStateStore;
use matrix_sdk_base::StateStore;
use nacre_engine::{Engine, vault::Vault};
use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{Anyone, Between, Device, PASSWORD, chat, find, forger::Liar, group, register, server};

const DAY: u64 = 24 * 60 * 60 * 1000;

/// Whatever says that a message was deleted.
fn forget_deletions(answer: &mut Value) {
    match answer {
        Value::Array(all) => {
            all.retain(|one| {
                one["type"] != "m.room.redaction" && one["unsigned"]["redacted_because"].is_null()
            });
            all.iter_mut().for_each(forget_deletions);
        }
        Value::Object(all) => all.values_mut().for_each(forget_deletions),
        _ => (),
    }
}

impl Device {
    /// Closed, and opened again after so many days.
    async fn comes_back_after(self, days: u64) -> Self {
        let Self {
            engine,
            secret,
            _dir,
            ..
        } = self;
        engine.dispatch("app.lock", json!({})).await.unwrap();
        drop(engine);
        let passcode = "2718281";
        // From a copy, since the app has its folder for itself.
        let copy = tempfile::tempdir().unwrap();
        std::fs::copy(
            _dir.path().join("vault.json"),
            copy.path().join("vault.json"),
        )
        .unwrap();
        let vault = Vault::new(copy.path(), secret.clone()).unwrap();
        let key = vault.open(Some(passcode)).unwrap();
        let store = SqliteStateStore::open_with_key(_dir.path().join("store"), Some(&*key));
        let store = store.await.unwrap();
        let name = b"nacre.last_online";
        let last = store.get_custom_value(name).await.unwrap().unwrap();
        let last: u64 = serde_json::from_slice(&last).unwrap();
        let last = (last - days * DAY).to_string().into_bytes();
        store.set_custom_value(name, last).await.unwrap();
        // What it asked last is a while ago.
        let name = b"nacre.own.ask_since";
        if let Some(asked) = store.get_custom_value(name).await.unwrap() {
            let mut asked: Value = serde_json::from_slice(&asked).unwrap();
            for clock in ["/at/here", "/at/there"] {
                if let Some(at) = asked.pointer_mut(clock) {
                    *at = json!(at.as_u64().unwrap().saturating_sub(3 * 60 * 1000));
                }
            }
            let asked = asked.to_string().into_bytes();
            store.set_custom_value(name, asked).await.unwrap();
        }
        drop(store);
        let engine = Engine::new(_dir.path(), secret.clone()).unwrap();
        let events = engine.events();
        let again = Self {
            events,
            engine,
            secret,
            _dir,
        };
        again.run("app.start", json!({})).await;
        let passcode = json!({ "passcode": passcode });
        again.run("app.unlock", passcode).await;
        again
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_was_away_for_long_hears_what_was_deleted_meanwhile() {
    let Some(server) = server() else { return };
    // The laptop's server keeps messages for thirty days.
    let to_laptop = Liar::new(&server).await;
    let between = Between::new(&to_laptop.address).await;
    let trouble = AtomicBool::new(true);
    between.set(move |request| {
        let asks = request.ends_with("/.well-known/nacre/keep");
        // The first time, something is wrong with it.
        asks.then(|| match trouble.swap(false, Ordering::Relaxed) {
            true => (502, json!({})),
            false => (200, json!(30)),
        })
    });
    let to_phone = Liar::new(&server).await;
    let ((alice, _, _), (phone, bob_id, recovery), laptop, mallory) = tokio::join!(
        register(&server, "alice"),
        register(&to_phone.address, "bob"),
        Device::new(),
        Anyone::new(&server)
    );
    let login = json!({ "server": between.address, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let recovery = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", recovery).await;
    let gone = chat(&alice, &phone, &bob_id).await;
    let stays = group(&alice, &[(&phone, &bob_id)]).await;
    for text in ["Say nothing", "Say this"] {
        alice
            .run("timeline.send", json!({ "room": stays, "text": text }))
            .await;
    }
    let own = json!({ "room": stays, "text": "Forget this" });
    phone.run("timeline.send", own).await;
    let last = json!({ "room": gone, "text": "The last word" });
    alice.run("timeline.send", last).await;
    let rooms = |many: usize| {
        move |list: &Value| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms.len() == many
        }
    };
    let list = "rooms.list";
    laptop.until("both", list, json!({}), rooms(2)).await;
    for text in ["Say nothing", "Say this", "Forget this"] {
        laptop.sees(&stays, text).await;
    }
    laptop.sees(&gone, "The last word").await;
    // That it is online is written down once.
    sleep(Duration::from_secs(2)).await;
    let passcode = json!({ "passcode": "2718281" });
    laptop.run("app.set_passcode", passcode).await;

    // Nothing of this gets to the laptop.
    let is_away = Arc::new(AtomicBool::new(true));
    let away = is_away.clone();
    to_laptop.tell(move |_, answer| {
        forget_deletions(answer);
        if away.load(Ordering::Relaxed)
            && let Some(notes) = answer.pointer_mut("/extensions/to_device/events")
        {
            *notes = json!([]);
        }
    });
    for (who, text) in [(&alice, "Say nothing"), (&phone, "Forget this")] {
        let event = who.sees(&stays, text).await["event"].clone();
        let delete = json!({ "room": stays, "event": event });
        who.run("timeline.delete", delete).await;
    }
    phone
        .messages(&stays, "one message", |all| {
            find(all, "Say nothing").is_none() && find(all, "Forget this").is_none()
        })
        .await;
    phone.run("rooms.leave", json!({ "room": gone })).await;
    phone.until("one chat", list, json!({}), rooms(1)).await;
    phone
        .run("account.set_receipts", json!({ "on": false }))
        .await;
    sleep(Duration::from_secs(3)).await;
    let still = laptop.run(list, json!({})).await;
    assert_eq!(still["rooms"].as_array().unwrap().len(), 2, "{still:#}");
    for text in ["Say nothing", "Say this", "Forget this"] {
        laptop.sees_whatever_is_missing(&stays, text).await;
    }

    // Somebody else asks the phone the same, and gets nothing.
    to_phone.take(|_| true);
    let ask = json!({ "since": 0 });
    let kind = "io.github.orion2809.known_ask";
    mallory.note(&bob_id, kind, ask).await;
    sleep(Duration::from_secs(3)).await;
    let told = to_phone.take(|path| path.contains("/sendToDevice/"));
    let told = serde_json::to_string(&told).unwrap();
    assert!(!told.contains(&mallory.user), "{told}");

    // The first answer gets lost, so it asks again.
    let laptop = laptop.comes_back_after(40).await;
    let asks = async || {
        let started = std::time::Instant::now();
        while to_phone
            .take(|path| path.contains("/sendToDevice/"))
            .is_empty()
        {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the phone never answered"
            );
            sleep(Duration::from_millis(300)).await;
        }
    };
    asks().await;
    // For so long the phone takes another question for the same one.
    sleep(Duration::from_secs(95)).await;
    let still = laptop.run(list, json!({})).await;
    assert_eq!(still["rooms"].as_array().unwrap().len(), 2, "{still:#}");
    is_away.store(false, Ordering::Relaxed);
    let laptop = laptop.comes_back_after(0).await;
    laptop.until("one chat", list, json!({}), rooms(1)).await;
    let left = laptop
        .messages(&stays, "one message", |all| {
            find(all, "Say nothing").is_none() && find(all, "Forget this").is_none()
        })
        .await;
    assert!(find(&left, "Say this").is_some(), "{left:#?}");
    let off = |answer: &Value| answer["on"] == false;
    let receipts = "account.receipts";
    laptop.until("the choice", receipts, json!({}), off).await;
    // It asks the server how long it keeps messages until it says so.
    let laptop = laptop.comes_back_after(0).await;
    let any = |away: &Value| !away.as_array().unwrap().is_empty();
    let away = laptop.until("that it was away", "account.absences", json!({}), any);
    let away = away.await;
    assert_eq!(away.as_array().unwrap().len(), 1, "{away}");
    // The search doesn't find it either.
    let found = laptop
        .run("timeline.search", json!({ "query": "nothing" }))
        .await;
    assert_eq!(found["results"], json!([]));
}
