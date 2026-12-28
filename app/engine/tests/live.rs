//! Runs the engine against a real server. Set `NACRE_TEST_SERVER`, for example
//! to `http://127.0.0.1:8008`. Without it these tests do nothing.

#![recursion_limit = "512"]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use nacre_engine::{
    Engine, Event,
    vault::{Secret, random_secret},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::broadcast,
    time::timeout,
};

const PASSWORD: &str = "correct horse battery 42";

fn server() -> Option<String> {
    let server = std::env::var("NACRE_TEST_SERVER").ok();
    if server.is_none() {
        eprintln!("NACRE_TEST_SERVER isn't set, so this test is skipped");
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,matrix_sdk::http_client=off".into()),
        )
        .with_test_writer()
        .try_init();
    server
}

struct Device {
    engine: Engine,
    events: broadcast::Receiver<Event>,
    secret: Secret,
    _dir: TempDir,
}

impl Device {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let secret = random_secret();
        let engine = Engine::new(dir.path(), secret.clone()).unwrap();
        let events = engine.events();
        assert_eq!(
            engine.dispatch("app.start", json!({})).await.unwrap()["phase"],
            "signed_out"
        );
        Self {
            engine,
            events,
            secret,
            _dir: dir,
        }
    }

    /// Run a command that has to work.
    async fn run(&self, command: &str, args: Value) -> Value {
        match timeout(
            Duration::from_secs(30),
            Box::pin(self.engine.dispatch(command, args)),
        )
        .await
        {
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
        timeout(Duration::from_secs(30), wait)
            .await
            .unwrap_or_else(|_| panic!("no {name} event"))
    }

    async fn until(
        &self,
        what: &str,
        command: &str,
        args: Value,
        fits: impl Fn(&Value) -> bool,
    ) -> Value {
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

    async fn messages(
        &self,
        room: &str,
        what: &str,
        fits: impl Fn(&[Value]) -> bool,
    ) -> Vec<Value> {
        let items = self
            .until(what, "timeline.open", json!({ "room": room }), |answer| {
                fits(answer["items"].as_array().unwrap())
            })
            .await;
        items["items"].as_array().unwrap().clone()
    }

    async fn sees(&self, room: &str, text: &str) -> Value {
        let items = self
            .messages(room, text, |items| find(items, text).is_some())
            .await;
        find(&items, text).unwrap().clone()
    }
}

fn find<'a>(items: &'a [Value], text: &str) -> Option<&'a Value> {
    items
        .iter()
        .find(|item| item["text"] == text && item["event"].is_string())
}

async fn register(server: &str, name: &str) -> (Device, String, String) {
    let device = Device::new().await;
    let username = format!(
        "{name}{:x}",
        u32::from_be_bytes(random_secret()[..4].try_into().unwrap())
    );
    let state = device
        .run(
            "account.register",
            json!({
                "server": server, "username": username, "password": PASSWORD, "name": name,
            }),
        )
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
    let room = alice
        .run("rooms.start_chat", json!({ "user": bob_id }))
        .await["room"]
        .as_str()
        .unwrap()
        .to_owned();
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == *room && r["invited"] == true)
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    alice
        .until(
            "both people",
            "rooms.info",
            json!({ "room": room }),
            |info| {
                info["people"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|p| p["invited"] == false)
                    .count()
                    == 2
            },
        )
        .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    bob.run("timeline.open", json!({ "room": room })).await;
    room
}

/// A group that Alice starts, with everybody in it.
async fn group(alice: &Device, others: &[(&Device, &str)]) -> String {
    let people: Vec<_> = others.iter().map(|(_, id)| id).collect();
    let room = alice
        .run(
            "rooms.start_group",
            json!({ "name": "Crew", "people": people }),
        )
        .await["room"]
        .as_str()
        .unwrap()
        .to_owned();
    for (person, _) in others {
        person
            .until("the invite", "rooms.list", json!({}), |list| {
                list["rooms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == *room)
            })
            .await;
        person.run("rooms.accept", json!({ "room": room })).await;
    }
    for person in others.iter().map(|(one, _)| *one).chain([alice]) {
        person
            .until("everyone", "rooms.info", json!({ "room": room }), |info| {
                info["people"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|p| p["invited"] == false)
                    .count()
                    == others.len() + 1
            })
            .await;
        person.run("timeline.open", json!({ "room": room })).await;
    }
    room
}

/// Someone's account without the app: what the server lets them write and read.
struct ByHand {
    server: String,
    user: String,
    token: String,
}

impl ByHand {
    async fn new(server: &str, user: &str) -> Self {
        let mut one = Self {
            server: server.to_owned(),
            user: user.to_owned(),
            token: String::new(),
        };
        let login = json!({
            "type": "m.login.password", "password": PASSWORD,
            "identifier": { "type": "m.id.user", "user": user },
        });
        let answer = one.ask("POST", "login", login).await;
        one.token = answer["access_token"].as_str().unwrap().to_owned();
        one
    }

    async fn ask(&self, method: &str, path: &str, body: Value) -> Value {
        let url = format!("{}/_matrix/client/v3/{path}", self.server);
        let mut ask = matrix_sdk::reqwest::Client::new()
            .request(method.parse().unwrap(), url)
            .bearer_auth(&self.token);
        if !body.is_null() {
            ask = ask.body(body.to_string());
        }
        let answer = ask.send().await.unwrap();
        let (status, text) = (answer.status(), answer.text().await.unwrap());
        assert!(status.is_success(), "{method} {path}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn send(&self, room: &str, kind: &str, content: Value) -> String {
        let id = u32::from_be_bytes(random_secret()[..4].try_into().unwrap());
        let path = format!("rooms/{room}/send/{kind}/{id}");
        let answer = self.ask("PUT", &path, content).await;
        answer["event_id"].as_str().unwrap().to_owned()
    }

    async fn remove_device(&self, device: &str) {
        let url = format!("{}/_matrix/client/v3/devices/{device}", self.server);
        let client = matrix_sdk::reqwest::Client::new();
        let ask = async |auth: Value| {
            let ask = client.delete(&url).bearer_auth(&self.token);
            let answer = ask.body(json!({ "auth": auth }).to_string()).send().await;
            let text = answer.unwrap().text().await.unwrap();
            serde_json::from_str::<Value>(&text).unwrap()
        };
        let session = ask(json!({})).await["session"].clone();
        let answer = ask(json!({
            "type": "m.login.password", "password": PASSWORD, "session": session,
            "identifier": { "type": "m.id.user", "user": self.user },
        }))
        .await;
        assert_eq!(answer, json!({}));
    }

    /// What the server still has of the encrypted messages that this person sent.
    async fn left_of(&self, room: &str, user: &str) -> usize {
        let path = format!("rooms/{room}/messages?dir=b&limit=100");
        let page = self.ask("GET", &path, Value::Null).await;
        let events = page["chunk"].as_array().unwrap();
        events
            .iter()
            .filter(|e| e["sender"] == *user && e["type"] == "m.room.encrypted")
            .filter(|e| !e["content"].as_object().unwrap().is_empty())
            .count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_message_doesnt_depend_on_what_others_wrote_about_it() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    // Bob didn't start the group, so he can delete only what is his.
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let carols_hand = ByHand::new(&server, &carol_id).await;
    let claim = async |event: &Value, marker: &str| {
        let content = json!({
            "msgtype": "m.text", "body": "* other words",
            "m.new_content": { "msgtype": "m.text", "body": "other words" },
            "m.relates_to": { "rel_type": "m.replace", "event_id": event },
        });
        carols_hand.send(&room, "m.room.message", content).await;
        carol
            .run("timeline.send", json!({ "room": room, "text": marker }))
            .await;
        bob.sees(&room, marker).await;
    };

    bob.run("timeline.send", json!({ "room": room, "text": "first" }))
        .await;
    let event = carol.sees(&room, "first").await["event"].clone();
    bob.run(
        "timeline.edit",
        json!({ "room": room, "event": event, "text": "first, corrected" }),
    )
    .await;
    carol.sees(&room, "first, corrected").await;
    claim(&event, "Carol was here").await;
    assert_eq!(carols_hand.left_of(&room, &bob_id).await, 2);
    bob.run("timeline.delete", json!({ "room": room, "event": event }))
        .await;
    assert_eq!(carols_hand.left_of(&room, &bob_id).await, 0);

    // The same for a message that deletes itself.
    alice
        .run("rooms.change", json!({ "room": room, "disappearing": 5 }))
        .await;
    bob.until("the time", "rooms.info", json!({ "room": room }), |info| {
        info["disappearing"] == 5
    })
    .await;
    bob.run("timeline.send", json!({ "room": room, "text": "second" }))
        .await;
    let event = carol.sees(&room, "second").await["event"].clone();
    claim(&event, "Carol was here again").await;
    for _ in 0..60 {
        if carols_hand.left_of(&room, &bob_id).await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the message is still on the server");
}

/// A way to the server on which requests with `stuck` in their address get lost.
struct Line {
    address: String,
    stuck: Arc<Mutex<Option<&'static str>>>,
}

impl Line {
    async fn new(server: &str) -> Self {
        let server = server.strip_prefix("http://").unwrap().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let stuck = Arc::new(Mutex::new(None::<&str>));
        let state = stuck.clone();
        tokio::spawn(async move {
            while let Ok((near, _)) = listener.accept().await {
                let far = TcpStream::connect(&server).await.unwrap();
                let (mut from_app, mut to_app) = near.into_split();
                let (mut from_server, mut to_server) = far.into_split();
                let state = state.clone();
                tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_app).await });
                tokio::spawn(async move {
                    let mut part = vec![0; 65536];
                    while let Ok(length @ 1..) = from_app.read(&mut part).await {
                        let stuck = *state.lock().unwrap();
                        let sent = String::from_utf8_lossy(&part[..length]);
                        if stuck.is_some_and(|stuck| sent.contains(stuck)) {
                            return;
                        }
                        if to_server.write_all(&part[..length]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Self { address, stuck }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_message_goes_only_to_the_person_it_was_written_to() {
    let Some(server) = server() else { return };
    let line = Line::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    alice
        .run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    bob.sees(&room, "Hello").await;

    *line.stuck.lock().unwrap() = Some("/send/");
    let text = "Only for you, Bob";
    alice
        .run("timeline.send", json!({ "room": room, "text": text }))
        .await;
    let waiting = |items: &[Value]| items.iter().find(|item| item["text"] == text).cloned();
    alice
        .messages(&room, "the waiting message", |items| {
            waiting(items).is_some_and(|m| m["state"] == "waiting")
        })
        .await;
    // Before it gets out, a third person comes in.
    bob.run("rooms.invite", json!({ "room": room, "user": carol_id }))
        .await;
    carol
        .until("the invite", "rooms.list", json!({}), |list| {
            !list["rooms"].as_array().unwrap().is_empty()
        })
        .await;
    carol.run("rooms.accept", json!({ "room": room })).await;
    alice
        .until(
            "three people",
            "rooms.info",
            json!({ "room": room }),
            |info| info["people"].as_array().unwrap().len() == 3,
        )
        .await;
    *line.stuck.lock().unwrap() = None;

    let items = alice
        .messages(&room, "an answer", |items| {
            waiting(items)
                .is_some_and(|m| ["sent", "failed"].contains(&m["state"].as_str().unwrap()))
        })
        .await;
    carol.run("timeline.open", json!({ "room": room })).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let carols = carol.run("timeline.open", json!({ "room": room })).await;
    assert!(
        find(carols["items"].as_array().unwrap(), text).is_none(),
        "Carol read it"
    );
    let message = waiting(&items).unwrap();
    assert_eq!(message["state"], "failed", "{message:#}");
    assert_eq!(message["problem"], "someone_else");

    // It goes out when the two are alone again and Alice says so.
    bob.run("rooms.remove", json!({ "room": room, "user": carol_id }))
        .await;
    alice
        .until(
            "two people",
            "rooms.info",
            json!({ "room": room }),
            |info| info["people"].as_array().unwrap().len() == 2,
        )
        .await;
    alice
        .run(
            "timeline.retry",
            json!({ "room": room, "transaction": message["transaction"] }),
        )
        .await;
    bob.sees(&room, text).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_kept_for_as_long_as_its_sender_saw() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    // Bob changes the setting while Alice writes. Her screen still says that messages stay.
    bob.run("rooms.change", json!({ "room": room, "disappearing": 30 }))
        .await;
    alice
        .until("the time", "rooms.info", json!({ "room": room }), |info| {
            info["disappearing"] == 30
        })
        .await;
    for (text, shown) in [("This stays", json!(0)), ("This goes", json!(30))] {
        alice
            .run(
                "timeline.send",
                json!({ "room": room, "text": text, "disappearing": shown }),
            )
            .await;
        let message = bob.sees(&room, text).await;
        assert_eq!(message["expires_at"].is_u64(), shown != 0, "{message:#}");
    }
}

/// Needs `NACRE_TEST_FILES=50000,120000`: what is fetched by itself of one file, and in a day.
#[tokio::test(flavor = "multi_thread")]
async fn files_come_by_themselves_but_not_without_end() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_TEST_FILES").as_deref() != Ok("50000,120000") {
        eprintln!("NACRE_TEST_FILES isn't set, so this test is skipped");
        return;
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let line = Line::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&line.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let send = async |name: &str, length: usize| {
        let file = json!({
            "room": room, "name": "file.pdf", "mime": "application/pdf", "caption": name,
            "data": STANDARD.encode(name.as_bytes()[..1].repeat(length)),
        });
        alice.run("timeline.send_file", file).await;
        let message = bob.sees(&room, name).await;
        let file = message["file"].clone();
        // It comes by itself a moment later.
        tokio::time::sleep(Duration::from_secs(1)).await;
        (message["event"].clone(), file)
    };
    let waiting = async |some: &[&Value]| {
        let uris: Vec<_> = some
            .iter()
            .map(|file| &file["source"]["file"]["url"])
            .collect();
        bob.until("what waits", "media.waiting", json!({}), |list| {
            *list == json!(uris)
        })
        .await;
    };
    let (_, large) = send("large", 60_000).await;
    waiting(&[&large]).await;
    let (message, first) = send("a", 45_000).await;
    let (_, second) = send("b", 45_000).await;
    let (_, third) = send("c", 45_000).await;
    waiting(&[&large, &third]).await;
    // Alice has them: she sent them.
    assert_eq!(alice.run("media.waiting", json!({})).await, json!([]));

    // Whoever wants it gets it.
    let get = |file: &Value, size: &Value| json!({ "source": file["source"], "size": size });
    let got = bob
        .run("media.get", get(&large, &large["info"]["size"]))
        .await;
    assert_eq!(
        STANDARD
            .decode(got["data"].as_str().unwrap())
            .unwrap()
            .len(),
        60_000
    );
    waiting(&[&third]).await;

    // What arrives has to be about as large as the message says.
    let (_, huge) = send("huge", 100_000).await;
    let refused = get(&huge, &json!(1_000));
    let refused = bob.engine.dispatch("media.get", refused).await;
    assert_eq!(refused.unwrap_err().code, "too_big");

    // A deleted message takes its file along.
    let from_here = async |file: &Value| {
        let got = bob.engine.dispatch("media.get", get(file, &Value::Null));
        timeout(Duration::from_secs(4), got)
            .await
            .is_ok_and(|got| got.is_ok())
    };
    alice
        .run("timeline.delete", json!({ "room": room, "event": message }))
        .await;
    bob.messages(&room, "the deletion", |items| {
        items.iter().any(|m| m["kind"] == "deleted")
    })
    .await;
    *line.stuck.lock().unwrap() = Some("/media/download/");
    assert!(from_here(&second).await, "the other file went as well");
    assert!(!from_here(&first).await, "the file is still on the device");
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_between_two_people() {
    let Some(server) = server() else { return };
    let ((alice, _, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;

    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "MARKER meet at the harbour" }),
        )
        .await;
    let first = bob.sees(&room, "MARKER meet at the harbour").await;
    assert_eq!(first["warning"], Value::Null);

    bob.run(
        "timeline.send",
        json!({
            "room": room, "text": "MARKER on my way", "reply_to": first["event"],
        }),
    )
    .await;
    let reply = alice.sees(&room, "MARKER on my way").await;
    assert_eq!(reply["reply"]["event"], first["event"]);

    alice
        .run(
            "timeline.react",
            json!({ "room": room, "event": reply["event"], "key": "🎉" }),
        )
        .await;
    bob.messages(&room, "the reaction", |items| {
        find(items, "MARKER on my way").is_some_and(|m| m["reactions"][0]["key"] == "🎉")
    })
    .await;

    alice
        .run(
            "timeline.edit",
            json!({
                "room": room, "event": first["event"], "text": "MARKER meet at the station",
            }),
        )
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
    let got = bob
        .run("media.get", json!({ "source": file["file"]["source"] }))
        .await;
    assert_eq!(
        STANDARD.decode(got["data"].as_str().unwrap()).unwrap(),
        picture.as_bytes()
    );

    bob.run(
        "timeline.delete",
        json!({ "room": room, "event": reply["event"] }),
    )
    .await;
    alice
        .messages(&room, "the deletion", |items| {
            items.iter().any(|m| m["kind"] == "deleted")
        })
        .await;

    bob.run("timeline.read", json!({ "room": room })).await;
    alice
        .messages(&room, "the read receipt", |items| {
            items.iter().any(|m| {
                m["read_by"]
                    .as_array()
                    .is_some_and(|by| by.contains(&json!(bob_id)))
            })
        })
        .await;

    // Search finds words on this device.
    bob.until(
        "the search result",
        "timeline.search",
        json!({ "query": "station" }),
        |found| !found["results"].as_array().unwrap().is_empty(),
    )
    .await;

    // A second device of Alice: it can't do anything until it's approved, and
    // reads the old messages afterwards.
    alice
        .until("the backup", "trust.protection", json!({}), |p| {
            p["backup"] == true
        })
        .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let name = alice.run("app.state", json!({})).await["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let laptop = Device::new().await;
    let state = laptop
        .run(
            "account.login",
            json!({ "server": server, "username": name, "password": PASSWORD }),
        )
        .await;
    assert_eq!(state["phase"], "needs_approval");
    let wrong = laptop
        .engine
        .dispatch(
            "trust.unlock_recovery",
            json!({ "recovery_key": "EsTx nope" }),
        )
        .await;
    assert_eq!(wrong.unwrap_err().code, "wrong_recovery_key");
    let answer = laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    assert!(answer["restored"].as_u64().unwrap() >= 2, "{answer}");
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");
    laptop
        .until("the chat", "rooms.list", json!({}), |list| {
            list["rooms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == *room)
        })
        .await;
    let old = laptop.sees(&room, "MARKER meet at the station").await;
    assert_eq!(
        old["warning"],
        Value::Null,
        "restored keys keep what is known of the sender"
    );

    // And it takes part from now on.
    laptop
        .run(
            "timeline.send",
            json!({ "room": room, "text": "MARKER from the laptop" }),
        )
        .await;
    let new = bob.sees(&room, "MARKER from the laptop").await;
    assert_eq!(new["warning"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_emoji_verifies_a_contact() {
    let Some(server) = server() else { return };
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    chat(&alice, &bob, &bob_id).await;
    assert_eq!(
        alice.run("trust.contact", json!({ "user": bob_id })).await["verified"],
        false
    );

    let flow = alice.run("trust.verify", json!({ "user": bob_id })).await["flow"].clone();
    let asked = bob
        .event("trust.verification", |e| e["step"] == "asked")
        .await;
    assert_eq!(asked["user"], *alice_id);
    bob.run("trust.verify_accept", json!({ "flow": asked["flow"] }))
        .await;

    let ours = alice
        .event("trust.verification", |e| e["step"] == "compare")
        .await;
    let theirs = bob
        .event("trust.verification", |e| e["step"] == "compare")
        .await;
    assert_eq!(ours["emoji"], theirs["emoji"]);
    assert_eq!(ours["emoji"].as_array().unwrap().len(), 7);

    alice
        .run("trust.verify_match", json!({ "flow": flow }))
        .await;
    bob.run("trust.verify_match", json!({ "flow": theirs["flow"] }))
        .await;
    alice
        .event("trust.verification", |e| e["step"] == "done")
        .await;
    bob.event("trust.verification", |e| e["step"] == "done")
        .await;
    alice
        .until(
            "verified",
            "trust.contact",
            json!({ "user": bob_id }),
            |c| c["verified"] == true,
        )
        .await;
    bob.until(
        "verified",
        "trust.contact",
        json!({ "user": alice_id }),
        |c| c["verified"] == true,
    )
    .await;
}

fn fresh_key(event: &Value, identity: &str) -> Option<(u64, String)> {
    (event["identity"] == *identity).then(|| {
        (
            event["index"].as_u64().unwrap(),
            event["key"].as_str().unwrap().to_owned(),
        )
    })
}

/// Needs `NACRE_CALL_SERVICE` as well, the address of the ticket service.
#[tokio::test(flavor = "multi_thread")]
async fn call_keys_go_to_the_people_in_the_call_and_change() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((mut alice, _, _), (mut bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;

    let started = alice
        .run("calls.join", json!({ "room": room, "video": true }))
        .await;
    assert_eq!(started["started"], true);
    let ring = bob.event("calls.ringing", |e| e["room"] == *room).await;
    assert_eq!(ring["video"], true);

    // Bob joins. He gets Alice's key, and it isn't the one from before he came.
    let joined = bob.run("calls.join", json!({ "room": room })).await;
    assert_eq!(joined["started"], false);
    assert_eq!(joined["call"], started["call"]);
    let alices = started["identity"].as_str().unwrap();
    let bobs = joined["identity"].as_str().unwrap();
    let got = bob
        .event("calls.key", |e| fresh_key(e, alices).is_some())
        .await;
    let (index, key) = fresh_key(&got, alices).unwrap();
    assert_ne!(json!(key), started["key"]);
    // Alice starts to use that same key, a moment later.
    let used = alice
        .event("calls.key", |e| {
            fresh_key(e, alices).is_some_and(|(i, _)| i == index)
        })
        .await;
    assert_eq!(fresh_key(&used, alices).unwrap().1, key);
    // And Alice has Bob's.
    let mut alice_again = alice;
    alice_again.events = alice_again.engine.events();
    alice_again
        .until(
            "both in the call",
            "calls.members",
            json!({ "room": room }),
            |call| call["members"].as_array().unwrap().len() == 2,
        )
        .await;

    // Carol is in the chat and not in the call: she's never sent a key.
    let mut carols = carol.engine.events();
    bob.run("calls.leave", json!({})).await;
    // Bob left, so Alice changes her key and no longer sends it to him.
    let after = alice_again
        .event("calls.key", |e| fresh_key(e, alices).is_some())
        .await;
    let (_, newest) = fresh_key(&after, alices).unwrap();
    assert_ne!(newest, key);
    tokio::time::sleep(Duration::from_secs(2)).await;
    while let Ok(event) = bob.events.try_recv() {
        assert!(
            event.event != "calls.key" || event.data["key"] != *newest,
            "Bob got a key after he left"
        );
    }
    while let Ok(event) = carols.try_recv() {
        assert_ne!(
            event.event, "calls.key",
            "Carol got a key without being in the call"
        );
    }
    assert_ne!(bobs, alices);
    alice_again.run("calls.leave", json!({})).await;
    carol
        .until(
            "the end of the call",
            "calls.members",
            json!({ "room": room }),
            |call| call["members"].as_array().unwrap().is_empty(),
        )
        .await;
}

/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_gets_a_new_key_when_someone_leaves_the_chat_or_loses_their_device() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (mut bob, bob_id, _), (carol, carol_id, _), (dave, dave_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "dave")
    );
    let others = [(&bob, &*bob_id), (&carol, &*carol_id), (&dave, &*dave_id)];
    let room = group(&alice, &others).await;
    let alices = alice.run("calls.join", json!({ "room": room })).await["identity"].clone();
    let alices = alices.as_str().unwrap();
    let mut keys = Vec::new();
    for person in [&bob, &carol, &dave] {
        person.run("calls.join", json!({ "room": room })).await;
        keys.push(person.engine.events());
    }
    // Wait until the call is quiet.
    let mut heard = alice.engine.events();
    let mut new_key = async |within: Duration| {
        let next = async {
            loop {
                if let Ok(event) = heard.recv().await
                    && event.event == "calls.key"
                    && let Some((_, key)) = fresh_key(&event.data, alices)
                {
                    return key;
                }
            }
        };
        timeout(within, next).await.ok()
    };
    while new_key(Duration::from_secs(4)).await.is_some() {}

    alice
        .run("rooms.remove", json!({ "room": room, "user": bob_id }))
        .await;
    let first = new_key(Duration::from_secs(6)).await;
    let first = first.expect("no new key after Bob was removed");
    bob.event("calls.removed", |e| e["room"] == *room).await;

    // Carol's phone is taken off her account from elsewhere. It can't say goodbye.
    let elsewhere = ByHand::new(&server, &carol_id).await;
    let phone = carol.run("app.state", json!({})).await["device_id"].clone();
    elsewhere.remove_device(phone.as_str().unwrap()).await;
    let second = new_key(Duration::from_secs(6)).await;
    let second = second.expect("no new key after Carol's phone was removed");

    tokio::time::sleep(Duration::from_secs(1)).await;
    let got = |events: &mut broadcast::Receiver<Event>, key: &str| {
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| event.data["key"] == *key)
    };
    assert!(!got(&mut keys[0], &first), "Bob got the key after him");
    assert!(
        !got(&mut keys[1], &second),
        "Carol's phone got the key after it"
    );
    assert!(got(&mut keys[2], &second), "Dave didn't get the last key");
}

/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_real_call_from_someone_welcome_rings() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let call_and_hang_up = async || {
        alice.run("calls.join", json!({ "room": room })).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        alice.run("calls.leave", json!({})).await;
    };
    let rings = |events: &mut broadcast::Receiver<Event>| {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| event.event == "calls.ringing")
            .count()
    };
    let mut events = bob.engine.events();

    // Bob's phone was off, and the call is over when it comes back.
    bob.run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    bob.run("app.lock", json!({})).await;
    call_and_hang_up().await;
    bob.run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(rings(&mut events), 0, "it rang for a call that was over");

    call_and_hang_up().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(rings(&mut events), 1, "a real call");

    let block = async |on: bool| {
        bob.run("people.block", json!({ "user": alice_id, "on": on }))
            .await;
        bob.until("the list", "people.blocked", json!({}), |list| {
            list["people"].as_array().unwrap().is_empty() != on
        })
        .await;
    };
    block(true).await;
    call_and_hang_up().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(rings(&mut events), 0, "someone who is blocked rang");

    // The sixth call within a minute, blocked ones aside, stays silent.
    block(false).await;
    for _ in 0..4 {
        call_and_hang_up().await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(rings(&mut events), 3, "it rang too often");
}

/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_starts_later_calls_nobody_away() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let started = alice.run("calls.join", json!({ "room": room })).await;
    tokio::time::sleep(Duration::from_secs(12)).await;

    // Another device of Bob's says that it has been in another call for an hour.
    let hour_ago = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        - 3_600_000;
    let hand = ByHand::new(&server, &bob_id).await;
    let mut events = alice.engine.events();
    hand.ask(
        "PUT",
        &format!("rooms/{room}/state/org.matrix.msc3401.call.member/_{bob_id}_OTHER_m.call"),
        json!({
            "device_id": "OTHER", "created_ts": hour_ago, "io.github.orion2809.call": "another",
        }),
    )
    .await;
    let look = async {
        loop {
            if let Ok(event) = events.recv().await
                && event.event == "calls.members"
            {
                return event.data;
            }
        }
    };
    let seen = timeout(Duration::from_secs(10), look).await.unwrap();
    assert_eq!(seen["call"], started["call"]);
    assert_eq!(seen["members"].as_array().unwrap().len(), 1);
}

/// How long a bigger group takes. `NACRE_TEST_GROUP=40 cargo test --release --test live many -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes a minute or more"]
async fn a_group_of_many() {
    let Some(server) = server() else { return };
    let size: usize = std::env::var("NACRE_TEST_GROUP").map_or(20, |size| {
        size.parse().expect("NACRE_TEST_GROUP is a number")
    });
    let mut people = Vec::new();
    while people.len() < size {
        let some = (size - people.len()).min(8);
        people.extend(
            futures_util::future::join_all((0..some).map(|_| register(&server, "many"))).await,
        );
    }
    let others: Vec<_> = people[1..].iter().map(|(_, id, _)| id).collect();
    let alice = &people[0].0;
    let start = std::time::Instant::now();
    let took = |what: &str| {
        println!(
            "{what}: {:.1} s after the start",
            start.elapsed().as_secs_f32()
        )
    };
    let room = alice
        .run(
            "rooms.start_group",
            json!({ "name": "Many", "people": others }),
        )
        .await["room"]
        .as_str()
        .unwrap()
        .to_owned();
    took("the group is made");
    for (one, _, _) in &people[1..] {
        one.until("the invite", "rooms.list", json!({}), |list| {
            list["rooms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == *room)
        })
        .await;
        one.run("rooms.accept", json!({ "room": room })).await;
    }
    alice
        .until("everyone", "rooms.info", json!({ "room": room }), |info| {
            info["people"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["invited"] == false)
                .count()
                == size
        })
        .await;
    took("everyone is in");
    futures_util::future::join_all(
        people
            .iter()
            .map(|(one, _, _)| one.run("timeline.open", json!({ "room": room }))),
    )
    .await;

    // The first message starts a session with every device, the second only uses them.
    for text in ["first", "second", "third"] {
        let sent = std::time::Instant::now();
        alice
            .run("timeline.send", json!({ "room": room, "text": text }))
            .await;
        let mut waits =
            futures_util::future::join_all(people[1..].iter().map(async |(one, id, _)| {
                for _ in 0..360 {
                    let answer = one.run("timeline.open", json!({ "room": room })).await;
                    if find(answer["items"].as_array().unwrap(), text).is_some() {
                        return sent.elapsed().as_secs_f32();
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                println!("{id} can't read it");
                f32::INFINITY
            }))
            .await;
        waits.sort_by(f32::total_cmp);
        println!(
            "the {text} message reached half of {size} people after {:.2} s and the last one after {:.2} s",
            waits[waits.len() / 2],
            waits.last().unwrap()
        );
        let never = waits.iter().filter(|wait| wait.is_infinite()).count();
        assert_eq!(never, 0, "{never} people never read the {text} message");
    }
    // Someone leaves, so everyone gets a new key.
    people[1]
        .0
        .run("rooms.leave", json!({ "room": room }))
        .await;
    alice
        .until("one fewer", "rooms.info", json!({ "room": room }), |info| {
            info["people"].as_array().unwrap().len() == size - 1
        })
        .await;
    let sent = std::time::Instant::now();
    people[2]
        .0
        .run(
            "timeline.send",
            json!({ "room": room, "text": "from another" }),
        )
        .await;
    futures_util::future::join_all(
        people[3..]
            .iter()
            .map(|(one, _, _)| one.sees(&room, "from another")),
    )
    .await;
    println!(
        "another person's first message, with a new key: {:.2} s",
        sent.elapsed().as_secs_f32()
    );
}

/// The server deletes messages after a while. The phone's own copy has to stay, also for someone who
/// was away in between and never got some of them.
///
/// `NACRE_TEST_FORGET` is a command that makes the server forget a room's history and all files up to now.
#[tokio::test(flavor = "multi_thread")]
async fn history_stays_on_the_phone_when_the_server_forgets_it() {
    let Some(server) = server() else { return };
    let Ok(forget) = std::env::var("NACRE_TEST_FORGET") else {
        eprintln!("NACRE_TEST_FORGET isn't set, so this test is skipped");
        return;
    };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let send = async |from: u32, to: u32| {
        for number in from..=to {
            alice
                .run(
                    "timeline.send",
                    json!({ "room": room, "text": format!("Message {number}") }),
                )
                .await;
        }
    };
    send(1, 30).await;
    bob.sees(&room, "Message 30").await;
    bob.sees(&room, "Message 1").await;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let picture = b"A picture".repeat(500);
    alice
        .run(
            "timeline.send_file",
            json!({
                "room": room, "name": "pier.png", "mime": "image/png", "width": 40, "height": 30,
                "data": STANDARD.encode(&picture), "caption": "The pier",
            }),
        )
        .await;
    let file = bob.sees(&room, "The pier").await;
    // Bob never opens it. It has to come by itself.
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Bob's phone is off for weeks. The lock closes everything the way turning it off does.
    bob.run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    bob.run("app.lock", json!({})).await;
    let Device {
        engine,
        secret,
        _dir: dir,
        ..
    } = bob;
    drop(engine);
    send(31, 100).await;
    alice.sees(&room, "Message 100").await;
    let status = std::process::Command::new("sh")
        .args(["-c", &format!("{forget} \"$1\""), "forget", &room])
        .status()
        .unwrap();
    assert!(status.success());
    send(101, 103).await;

    let engine = Engine::new(dir.path(), secret.clone()).unwrap();
    let bob = Device {
        events: engine.events(),
        engine,
        secret,
        _dir: dir,
    };
    bob.run("app.start", json!({})).await;
    bob.run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    for (who, name) in [(&bob, "Bob"), (&alice, "Alice")] {
        who.run("timeline.open", json!({ "room": room })).await;
        who.sees(&room, "Message 103").await;
        for _ in 0..12 {
            let answer = who.run("timeline.older", json!({ "room": room })).await;
            if answer["at_start"] == true {
                break;
            }
        }
        let items = who.run("timeline.open", json!({ "room": room })).await["items"].clone();
        let items = items.as_array().unwrap();
        let texts: Vec<_> = items
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect();
        println!("{name} sees {} items: {texts:?}", items.len());
        for number in [1, 15, 30, 101, 103] {
            assert!(
                texts.contains(&format!("Message {number}").as_str()),
                "{name} lost message {number}"
            );
        }
        let broken: Vec<_> = items
            .iter()
            .filter(|item| item["kind"] == "undecryptable")
            .collect();
        assert!(broken.is_empty(), "{name} sees errors: {broken:?}");
    }
    let got = bob
        .run("media.get", json!({ "source": file["file"]["source"] }))
        .await;
    assert_eq!(
        STANDARD.decode(got["data"].as_str().unwrap()).unwrap(),
        picture
    );
}
