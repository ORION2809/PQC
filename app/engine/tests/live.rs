//! Runs the engine against a real server. Set `NACRE_TEST_SERVER`, for example
//! to `http://127.0.0.1:8008`. Without it these tests do nothing.

#![recursion_limit = "512"]

use std::time::Duration;

use nacre_engine::{Engine, Event, vault::random_secret};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{sync::broadcast, time::timeout};

const PASSWORD: &str = "correct horse battery 42";

fn server() -> Option<String> {
    let server = std::env::var("NACRE_TEST_SERVER").ok();
    if server.is_none() {
        eprintln!("NACRE_TEST_SERVER isn't set, so this test is skipped");
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,matrix_sdk::http_client=off".into()))
        .with_test_writer()
        .try_init();
    server
}

struct Device {
    engine: Engine,
    events: broadcast::Receiver<Event>,
    _dir: TempDir,
}

impl Device {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), random_secret()).unwrap();
        let events = engine.events();
        assert_eq!(engine.dispatch("app.start", json!({})).await.unwrap()["phase"], "signed_out");
        Self { engine, events, _dir: dir }
    }

    /// Run a command that has to work.
    async fn run(&self, command: &str, args: Value) -> Value {
        match timeout(Duration::from_secs(30), Box::pin(self.engine.dispatch(command, args))).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(error)) => panic!("{command}: {error}"),
            Err(_) => panic!("{command} took too long"),
        }
    }

    async fn event(&mut self, name: &str, fits: impl Fn(&Value) -> bool) -> Value {
        let wait = async {
            loop {
                match self.events.recv().await {
                    Ok(event) if event.event == name && fits(&event.data) => return event.data,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => (),
                    Err(error) => panic!("no more events: {error}"),
                }
            }
        };
        timeout(Duration::from_secs(30), wait).await.unwrap_or_else(|_| panic!("no {name} event"))
    }

    async fn until(&self, what: &str, command: &str, args: Value, fits: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..120 {
            last = self.run(command, args.clone()).await;
            if fits(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("never saw {what}: {last:#}");
    }

    async fn messages(&self, room: &str, what: &str, fits: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let items = self
            .until(what, "timeline.open", json!({ "room": room }), |answer| {
                fits(answer["items"].as_array().unwrap())
            })
            .await;
        items["items"].as_array().unwrap().clone()
    }

    async fn sees(&self, room: &str, text: &str) -> Value {
        let items = self.messages(room, text, |items| find(items, text).is_some()).await;
        find(&items, text).unwrap().clone()
    }
}

fn find<'a>(items: &'a [Value], text: &str) -> Option<&'a Value> {
    items.iter().find(|item| item["text"] == text && item["event"].is_string())
}

async fn register(server: &str, name: &str) -> (Device, String, String) {
    let device = Device::new().await;
    let username = format!("{name}{:x}", u32::from_be_bytes(random_secret()[..4].try_into().unwrap()));
    let state = device
        .run("account.register", json!({
            "server": server, "username": username, "password": PASSWORD, "name": name,
        }))
        .await;
    assert_eq!(state["phase"], "needs_recovery");
    let recovery = device.run("trust.create_recovery", json!({})).await["recovery_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = device.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "ready");
    assert_eq!(state["protection"]["backup"], true);
    let user = state["user_id"].as_str().unwrap().to_owned();
    (device, user, recovery)
}

async fn chat(alice: &Device, bob: &Device, bob_id: &str) -> String {
    let room = alice.run("rooms.start_chat", json!({ "user": bob_id })).await["room"]
        .as_str()
        .unwrap()
        .to_owned();
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"].as_array().unwrap().iter().any(|r| r["id"] == *room && r["invited"] == true)
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    alice.until("both people", "rooms.info", json!({ "room": room }), |info| {
        info["people"].as_array().unwrap().iter().filter(|p| p["invited"] == false).count() == 2
    })
    .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    bob.run("timeline.open", json!({ "room": room })).await;
    room
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_between_two_people() {
    let Some(server) = server() else { return };
    let ((alice, _, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;

    alice.run("timeline.send", json!({ "room": room, "text": "MARKER meet at the harbour" })).await;
    let first = bob.sees(&room, "MARKER meet at the harbour").await;
    assert_eq!(first["warning"], Value::Null);

    bob.run("timeline.send", json!({
        "room": room, "text": "MARKER on my way", "reply_to": first["event"],
    }))
    .await;
    let reply = alice.sees(&room, "MARKER on my way").await;
    assert_eq!(reply["reply"]["event"], first["event"]);

    alice.run("timeline.react", json!({ "room": room, "event": reply["event"], "key": "🎉" })).await;
    bob.messages(&room, "the reaction", |items| {
        find(items, "MARKER on my way").is_some_and(|m| m["reactions"][0]["key"] == "🎉")
    })
    .await;

    alice.run("timeline.edit", json!({
        "room": room, "event": first["event"], "text": "MARKER meet at the station",
    }))
    .await;
    let edited = bob.sees(&room, "MARKER meet at the station").await;
    assert_eq!(edited["edited"], true);

    let picture = "MARKERFILE".repeat(500);
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    alice.run("timeline.send_file", json!({
        "room": room, "name": "MARKERNAME.png", "mime": "image/png", "width": 40, "height": 30,
        "data": STANDARD.encode(&picture), "caption": "MARKER caption",
    }))
    .await;
    let file = bob.sees(&room, "MARKER caption").await;
    assert_eq!(file["type"], "image");
    let got = bob.run("media.get", json!({ "source": file["file"]["source"] })).await;
    assert_eq!(STANDARD.decode(got["data"].as_str().unwrap()).unwrap(), picture.as_bytes());

    bob.run("timeline.delete", json!({ "room": room, "event": reply["event"] })).await;
    alice.messages(&room, "the deletion", |items| items.iter().any(|m| m["kind"] == "deleted")).await;

    bob.run("timeline.read", json!({ "room": room })).await;
    alice.messages(&room, "the read receipt", |items| {
        items.iter().any(|m| m["read_by"].as_array().is_some_and(|by| by.contains(&json!(bob_id))))
    })
    .await;

    // Search finds words on this device.
    bob.until("the search result", "timeline.search", json!({ "query": "station" }), |found| {
        !found["results"].as_array().unwrap().is_empty()
    })
    .await;

    // A second device of Alice: it can't do anything until it's approved, and
    // reads the old messages afterwards.
    alice.until("the backup", "trust.protection", json!({}), |p| p["backup"] == true).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let name = alice.run("app.state", json!({})).await["user_id"].as_str().unwrap().to_owned();
    let laptop = Device::new().await;
    let state = laptop
        .run("account.login", json!({ "server": server, "username": name, "password": PASSWORD }))
        .await;
    assert_eq!(state["phase"], "needs_approval");
    let wrong = laptop.engine.dispatch("trust.unlock_recovery", json!({ "recovery_key": "EsTx nope" })).await;
    assert_eq!(wrong.unwrap_err().code, "wrong_recovery_key");
    let answer = laptop.run("trust.unlock_recovery", json!({ "recovery_key": recovery })).await;
    assert!(answer["restored"].as_u64().unwrap() >= 2, "{answer}");
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");
    laptop.until("the chat", "rooms.list", json!({}), |list| {
        list["rooms"].as_array().unwrap().iter().any(|r| r["id"] == *room)
    })
    .await;
    let old = laptop.sees(&room, "MARKER meet at the station").await;
    assert_eq!(old["warning"], Value::Null, "restored keys keep what is known of the sender");

    // And it takes part from now on.
    laptop.run("timeline.send", json!({ "room": room, "text": "MARKER from the laptop" })).await;
    let new = bob.sees(&room, "MARKER from the laptop").await;
    assert_eq!(new["warning"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_emoji_verifies_a_contact() {
    let Some(server) = server() else { return };
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    chat(&alice, &bob, &bob_id).await;
    assert_eq!(alice.run("trust.contact", json!({ "user": bob_id })).await["verified"], false);

    let flow = alice.run("trust.verify", json!({ "user": bob_id })).await["flow"].clone();
    let asked = bob.event("trust.verification", |e| e["step"] == "asked").await;
    assert_eq!(asked["user"], *alice_id);
    bob.run("trust.verify_accept", json!({ "flow": asked["flow"] })).await;

    let ours = alice.event("trust.verification", |e| e["step"] == "compare").await;
    let theirs = bob.event("trust.verification", |e| e["step"] == "compare").await;
    assert_eq!(ours["emoji"], theirs["emoji"]);
    assert_eq!(ours["emoji"].as_array().unwrap().len(), 7);

    alice.run("trust.verify_match", json!({ "flow": flow })).await;
    bob.run("trust.verify_match", json!({ "flow": theirs["flow"] })).await;
    alice.event("trust.verification", |e| e["step"] == "done").await;
    bob.event("trust.verification", |e| e["step"] == "done").await;
    alice.until("verified", "trust.contact", json!({ "user": bob_id }), |c| c["verified"] == true).await;
    bob.until("verified", "trust.contact", json!({ "user": alice_id }), |c| c["verified"] == true).await;
}
