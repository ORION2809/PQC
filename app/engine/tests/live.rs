//! Runs the engine against a real server. Set `NACRE_TEST_SERVER`, for example
//! to `http://127.0.0.1:8008`. Without it these tests do nothing.

#![recursion_limit = "512"]

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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
        // Where all of them have to run, nobody reads that one was skipped.
        let must = std::env::var_os("NACRE_MUST_RUN").is_some();
        assert!(!must, "NACRE_TEST_SERVER isn't set");
        eprintln!("NACRE_TEST_SERVER isn't set, so this test is skipped");
    } else if std::env::var_os("NACRE_MUST_RUN").is_some() {
        std::env::var("NACRE_CALL_SERVICE").expect("the tests of calls need it");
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

/// Stands between a device and the server, and answers some requests itself.
struct Between {
    address: String,
    /// For each request, by its method and path: an answer of its own, or nothing to pass it on.
    answer: Arc<Mutex<Meddle>>,
    /// Whether the server gets the request, and its answer is lost.
    lose: Arc<Mutex<Lose>>,
    /// Whether what the server answers from now on is lost, also to a request from before.
    is_cut: Arc<AtomicBool>,
}
type Meddle = Box<dyn Fn(&str) -> Option<(u16, Value)> + Send>;
type Lose = Box<dyn Fn(&str) -> bool + Send>;

impl Between {
    async fn new(server: &str) -> Self {
        let server = server.strip_prefix("http://").unwrap().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let answer: Arc<Mutex<Meddle>> = Arc::new(Mutex::new(Box::new(|_| None)));
        let lose: Arc<Mutex<Lose>> = Arc::new(Mutex::new(Box::new(|_| false)));
        let is_cut = Arc::new(AtomicBool::new(false));
        let (meddle, loses, cut) = (answer.clone(), lose.clone(), is_cut.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (server, meddle) = (server.clone(), meddle.clone());
                let (loses, cut) = (loses.clone(), cut.clone());
                tokio::spawn(
                    async move { Self::pass(stream, &server, &meddle, &loses, &cut).await },
                );
            }
        });
        Self {
            address,
            answer,
            lose,
            is_cut,
        }
    }

    fn cut(&self, is_cut: bool) {
        self.is_cut.store(is_cut, Ordering::SeqCst);
    }

    fn lose_answers(&self, which: impl Fn(&str) -> bool + Send + 'static) {
        *self.lose.lock().unwrap() = Box::new(which);
    }

    fn set(&self, answer: impl Fn(&str) -> Option<(u16, Value)> + Send + 'static) {
        *self.answer.lock().unwrap() = Box::new(answer);
    }

    /// One request for each connection.
    async fn pass(
        mut stream: TcpStream,
        server: &str,
        meddle: &Mutex<Meddle>,
        loses: &Mutex<Lose>,
        cut: &AtomicBool,
    ) -> std::io::Result<()> {
        let mut bytes = Vec::new();
        let end = loop {
            if let Some(end) = bytes.windows(4).position(|four| four == b"\r\n\r\n") {
                break end + 4;
            }
            if stream.read_buf(&mut bytes).await? == 0 {
                return Ok(());
            }
        };
        let head = String::from_utf8_lossy(&bytes[..end]).to_string();
        let mut lines: Vec<_> = head.trim_end().split("\r\n").collect();
        let length = lines
            .iter()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        while bytes.len() < end + length {
            if stream.read_buf(&mut bytes).await? == 0 {
                return Ok(());
            }
        }
        let what = lines[0].rsplit_once(' ').unwrap().0;
        let is_lost = loses.lock().unwrap()(what);
        let own = meddle.lock().unwrap()(what);
        if let Some((status, body)) = own {
            let body = body.to_string();
            let answer = format!(
                "HTTP/1.1 {status} No\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            return stream.write_all(answer.as_bytes()).await;
        }
        lines.retain(|line| !line.to_lowercase().starts_with("connection:"));
        lines.push("connection: close");
        let mut to = TcpStream::connect(server).await?;
        to.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
            .await?;
        to.write_all(&bytes[end..]).await?;
        if is_lost {
            tokio::io::copy(&mut to, &mut tokio::io::sink()).await?;
            return Ok(());
        }
        // A request for news waits for a while.
        let mut first = Vec::new();
        to.read_buf(&mut first).await?;
        if cut.load(Ordering::SeqCst) {
            return Ok(());
        }
        stream.write_all(&first).await?;
        tokio::io::copy(&mut to, &mut stream).await?;
        stream.shutdown().await
    }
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

    /// The app is closed, whatever it was doing, and opened again.
    async fn starts_again(self) -> Self {
        let passcode = json!({ "passcode": "2718281" });
        self.run("app.set_passcode", passcode.clone()).await;
        self.run("app.lock", json!({})).await;
        let Self {
            engine,
            secret,
            _dir,
            ..
        } = self;
        drop(engine);
        let engine = Engine::new(_dir.path(), secret.clone()).unwrap();
        let again = Self {
            events: engine.events(),
            engine,
            secret,
            _dir,
        };
        again.run("app.start", json!({})).await;
        again.run("app.unlock", passcode).await;
        again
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

    /// Nothing is ever said to be missing, unless a test means it.
    async fn sees(&self, room: &str, text: &str) -> Value {
        let found = self.sees_whatever_is_missing(room, text).await;
        let said = self.run("timeline.missing", json!({ "room": room })).await;
        let mut kinds = said.as_object().unwrap().values();
        assert!(kinds.all(|kind| *kind == json!([])), "after {text}: {said}");
        found
    }

    async fn sees_whatever_is_missing(&self, room: &str, text: &str) -> Value {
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
    // Until the user says that they have it, it doesn't count.
    let state = device.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "needs_recovery");
    let kept = json!({ "recovery_key": recovery });
    let state = device.run("trust.recovery_kept", kept).await;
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
    device: String,
}

impl ByHand {
    async fn new(server: &str, user: &str) -> Self {
        let mut one = Self {
            server: server.to_owned(),
            user: user.to_owned(),
            token: String::new(),
            device: String::new(),
        };
        // The server lets nobody else do by hand what an app that isn't approved never does.
        let id = u64::from_be_bytes(random_secret()[..8].try_into().unwrap());
        let login = json!({
            "type": "m.login.password", "password": PASSWORD, "device_id": format!("BYHAND{id}"),
            "identifier": { "type": "m.id.user", "user": user },
        });
        let answer = one.ask("POST", "login", login).await;
        one.token = answer["access_token"].as_str().unwrap().to_owned();
        one.device = answer["device_id"].as_str().unwrap().to_owned();
        one
    }

    async fn ask(&self, method: &str, path: &str, mut body: Value) -> Value {
        // The server makes no chat that doesn't say who can read what was written before they came.
        if path == "createRoom" {
            let state = body["initial_state"].take();
            let mut state = state.as_array().cloned().unwrap_or_default();
            let kind = "m.room.history_visibility";
            if !state.iter().any(|one| one["type"] == kind) {
                let content = json!({ "history_visibility": "joined" });
                state.push(json!({ "type": kind, "state_key": "", "content": content }));
            }
            body["initial_state"] = state.into();
        }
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

/// Someone in a chat whose app sends whatever they like. Everything about their account is in order.
struct Anyone {
    client: matrix_sdk::Client,
    user: String,
}

impl Anyone {
    async fn new(server: &str) -> Self {
        use matrix_sdk::{authentication::matrix::MatrixSession, encryption::EncryptionSettings};
        let username = format!(
            "anyone{:x}",
            u32::from_be_bytes(random_secret()[..4].try_into().unwrap())
        );
        let made = matrix_sdk::reqwest::Client::new()
            .post(format!("{server}/_matrix/client/v3/register"))
            .body(
                json!({
                    "username": username, "password": PASSWORD, "auth": { "type": "m.login.dummy" },
                })
                .to_string(),
            )
            .send()
            .await
            .unwrap();
        let session: Value = serde_json::from_str(&made.text().await.unwrap()).unwrap();
        let client = matrix_sdk::Client::builder()
            .homeserver_url(server)
            .with_encryption_settings(EncryptionSettings {
                auto_enable_cross_signing: true,
                ..Default::default()
            })
            .build()
            .await
            .unwrap();
        let user = session["user_id"].as_str().unwrap().to_owned();
        let session: MatrixSession = serde_json::from_value(session).unwrap();
        client.restore_session(session).await.unwrap();
        client
            .encryption()
            .wait_for_e2ee_initialization_tasks()
            .await;
        let syncing = client.clone();
        tokio::spawn(async move { syncing.sync(Default::default()).await });
        Self { client, user }
    }

    /// One more approved device of somebody, with an app that says whatever it likes.
    async fn as_another_of(server: &str, user: &str, recovery: &str) -> Self {
        let client = matrix_sdk::Client::builder()
            .homeserver_url(server)
            .build()
            .await
            .unwrap();
        let sign_in = client.matrix_auth().login_username(user, PASSWORD);
        sign_in.send().await.unwrap();
        let encryption = client.encryption();
        encryption.wait_for_e2ee_initialization_tasks().await;
        let syncing = client.clone();
        tokio::spawn(async move { syncing.sync(Default::default()).await });
        let secrets = encryption.secret_storage();
        let store = secrets.open_secret_store(recovery);
        store.await.unwrap().import_secrets().await.unwrap();
        let user = user.to_owned();
        Self { client, user }
    }

    /// Say something to the others of this user, as their devices tell each other.
    async fn tell_own(&self, kind: &str, content: Value) {
        let encryption = self.client.encryption();
        let own = self.client.user_id().unwrap();
        encryption.request_user_identity(own).await.unwrap();
        let devices = encryption.get_user_devices(own).await.unwrap();
        let others = devices
            .devices()
            .filter(|one| Some(one.device_id()) != self.client.device_id());
        let others: Vec<_> = others.collect();
        let sent = encryption.encrypt_and_send_raw_to_device(
            others.iter().collect(),
            kind,
            matrix_sdk::ruma::serde::Raw::new(&content)
                .unwrap()
                .cast_unchecked(),
            matrix_sdk_base::crypto::CollectStrategy::AllDevices,
        );
        assert!(sent.await.unwrap().is_empty());
    }

    /// Go into the group that they were invited to.
    async fn join(&self, room: &str) {
        let room = matrix_sdk::ruma::RoomId::parse(room).unwrap();
        for _ in 0..120 {
            if let Some(known) = self.client.get_room(&room)
                && known.join().await.is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("no invite");
    }

    async fn send(&self, room: &str, kind: &str, content: Value) -> String {
        let id = matrix_sdk::ruma::RoomId::parse(room).unwrap();
        let room = self.client.get_room(&id).unwrap();
        let sent = room.send_raw(kind, content).await.unwrap();
        sent.response.event_id.to_string()
    }

    async fn delete(&self, room: &str, event: &str) {
        let id = matrix_sdk::ruma::RoomId::parse(room).unwrap();
        let event = matrix_sdk::ruma::EventId::parse(event).unwrap();
        let room = self.client.get_room(&id).unwrap();
        room.redact(&event, None, None).await.unwrap();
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
    // Nor does it look like the chat with Bob any more.
    let list = alice.run("rooms.list", json!({})).await;
    assert_eq!(list["rooms"][0]["direct"], false, "{list:#}");
    assert!(list["rooms"][0]["contact"].is_null(), "{list:#}");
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

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_is_over_leaves_the_device_without_the_server() {
    let Some(server) = server() else { return };
    let line = Line::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    alice
        .run("rooms.change", json!({ "room": room, "disappearing": 5 }))
        .await;
    // Nobody hears from the server that the message was deleted.
    *line.stuck.lock().unwrap() = Some("/redact/");
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "Ephemeral words", "disappearing": 5 }),
        )
        .await;
    bob.sees(&room, "Ephemeral words").await;
    let query = json!({ "query": "Ephemeral" });
    for device in [&alice, &bob] {
        device
            .messages(&room, "an empty message", |items| {
                items.iter().any(|m| m["kind"] == "deleted")
                    && !json!(items).to_string().contains("Ephemeral")
            })
            .await;
        device
            .until("nothing", "timeline.search", query.clone(), |found| {
                !found.to_string().contains("Ephemeral words")
            })
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_deleted_during_an_absence_goes_as_well() {
    let Some(server) = server() else { return };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let line = Line::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&line.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let file = json!({
        "room": room, "name": "plan.txt", "mime": "text/plain", "caption": "the plan",
        "data": STANDARD.encode([7; 600]),
    });
    alice.run("timeline.send_file", file.clone()).await;
    let message = bob.sees(&room, "the plan").await;
    let get = json!({ "source": message["file"]["source"], "size": Value::Null });
    let from_here = async || {
        let got = bob.engine.dispatch("media.get", get.clone());
        let got = timeout(Duration::from_secs(4), got).await;
        got.is_ok_and(|got| got.is_ok())
    };
    assert!(from_here().await);

    // Bob is away while the file is deleted and much is said.
    *line.stuck.lock().unwrap() = Some("/sync");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let event = alice.sees(&room, "the plan").await["event"].clone();
    alice
        .run("timeline.delete", json!({ "room": room, "event": event }))
        .await;
    for n in 0..60 {
        let text = format!("chatter {n}");
        alice
            .run("timeline.send", json!({ "room": room, "text": text }))
            .await;
    }
    alice.sees(&room, "chatter 59").await;
    *line.stuck.lock().unwrap() = None;
    bob.sees(&room, "chatter 59").await;
    for _ in 0..8 {
        bob.run("timeline.older", json!({ "room": room })).await;
    }
    bob.messages(&room, "the deletion", |items| {
        items
            .iter()
            .any(|m| m["event"] == message["event"] && m["kind"] == "deleted")
    })
    .await;
    *line.stuck.lock().unwrap() = Some("/media/download/");
    for _ in 0..20 {
        if !from_here().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the file is still on the device");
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
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let send = async |who: &Device, name: &str, length: usize| {
        let file = json!({
            "room": room, "name": "file.pdf", "mime": "application/pdf", "caption": name,
            "data": STANDARD.encode(name.as_bytes()[..1].repeat(length)),
        });
        who.run("timeline.send_file", file).await;
        let message = bob.sees(&room, name).await;
        let file = message["file"].clone();
        // It comes by itself a moment later.
        tokio::time::sleep(Duration::from_secs(1)).await;
        (message["event"].clone(), file)
    };
    let waiting = async |some: &[&Value]| {
        let some = some.iter();
        let some = some.map(|file| json!({ "source": file["source"], "gone": false }));
        let some = Value::from_iter(some);
        bob.until("what waits", "media.waiting", json!({}), |list| {
            *list == some
        })
        .await;
    };
    let (_, large) = send(&alice, "large", 60_000).await;
    waiting(&[&large]).await;
    let (message, first) = send(&alice, "a", 45_000).await;
    // One person's files take half of the day at most.
    let (_, third) = send(&alice, "b", 45_000).await;
    let (_, second) = send(&carol, "c", 45_000).await;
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
    let (_, huge) = send(&alice, "huge", 100_000).await;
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
    for _ in 0..10 {
        if !from_here(&first).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the file is still on the device");
}

/// Needs `NACRE_TEST_FILES` as above.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_whose_key_comes_later_has_its_files_as_well() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_TEST_FILES").as_deref() != Ok("50000,120000") {
        eprintln!("NACRE_TEST_FILES isn't set, so this test is skipped");
        return;
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let line = Line::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    // Bob asks for keys once more, and from then on that gets lost. Messages still come.
    *line.stuck.lock().unwrap() = Some(r#""conn_id":"encryption""#);
    alice
        .run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    // More than comes by itself, so it's listed as soon as Bob's device knows of it.
    let file = json!({
        "room": room, "name": "file.pdf", "mime": "application/pdf", "caption": "",
        "data": STANDARD.encode([7; 60_000]),
    });
    carol.run("timeline.send_file", file).await;
    // Nobody opens the chat meanwhile.
    bob.until("something new", "rooms.list", json!({}), |list| {
        let rooms = list["rooms"].as_array().unwrap();
        rooms.iter().any(|r| r["unread"].as_u64() > Some(1))
    })
    .await;
    assert_eq!(bob.run("media.waiting", json!({})).await, json!([]));
    *line.stuck.lock().unwrap() = None;
    bob.until("the file", "media.waiting", json!({}), |list| {
        list.as_array().is_some_and(|all| all.len() == 1)
    })
    .await;
}

/// Needs `NACRE_TEST_FILES` as above.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_cant_be_opened_count_as_well() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_TEST_FILES").as_deref() != Ok("50000,120000") {
        eprintln!("NACRE_TEST_FILES isn't set, so this test is skipped");
        return;
    }
    let ((bob, _, _), carol) = tokio::join!(register(&server, "bob"), Anyone::new(&server));
    let people = json!({ "name": "Crew", "people": [carol.user] });
    let room = bob.run("rooms.start_group", people).await["room"].clone();
    let room = room.as_str().unwrap();
    carol.join(room).await;
    bob.until("everyone", "rooms.info", json!({ "room": room }), |info| {
        let people = info["people"].as_array().unwrap();
        people.iter().filter(|one| one["invited"] == false).count() == 2
    })
    .await;
    bob.run("timeline.open", json!({ "room": room })).await;
    let upload = async |length: usize| {
        let bytes = matrix_sdk::reqwest::Client::new()
            .post(format!("{server}/_matrix/media/v3/upload"))
            .bearer_auth(carol.client.access_token().unwrap())
            .body(vec![7; length]);
        let answer = bytes.send().await.unwrap().text().await.unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        json!({
            "url": answer["content_uri"], "v": "v2", "iv": "AAAAAAAAAAAAAAAAAAAAAA",
            "hashes": { "sha256": "A".repeat(43) },
            "key": { "kty": "oct", "key_ops": ["encrypt", "decrypt"], "alg": "A256CTR",
                     "ext": true, "k": "A".repeat(43) },
        })
    };
    let mut last = Value::Null;
    for _ in 0..2 {
        last = upload(45_000).await;
        let content = json!({
            "msgtype": "m.file", "body": "a file", "filename": "a file", "file": last,
            "info": { "size": 45_000 },
        });
        carol.send(room, "m.room.message", content).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let is_last = |one: &Value| one["source"]["file"]["url"] == last["url"];
    bob.until("what waits", "media.waiting", json!({}), |list| {
        list.as_array().unwrap().iter().any(is_last)
    })
    .await;

    // The same for the small pictures that a chat shows by itself.
    let refused = async |file: &Value, size: Value| {
        let args = json!({ "source": { "file": file }, "size": size, "unasked": true });
        let answer = bob.engine.dispatch("media.get", args).await;
        answer.unwrap_err().code
    };
    assert_eq!(refused(&last, json!(45_000)).await, "later");
    let large = upload(3_000_000).await;
    assert_eq!(refused(&large, json!(null)).await, "too_big");
}

/// Who answers what is encrypted, so nobody may ask the server for an answered message.
#[tokio::test(flavor = "multi_thread")]
async fn a_quote_that_isnt_here_asks_the_server_for_nothing() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (carol, carol_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "carol"),
        register(&between.address, "bob")
    );
    let people = json!({ "name": "Crew", "people": [carol_id] });
    let room = alice.run("rooms.start_group", people).await["room"].clone();
    let room = room.as_str().unwrap();
    let join = async |who: &Device| {
        who.until("the invite", "rooms.list", json!({}), |list| {
            list["rooms"][0]["id"] == *room
        })
        .await;
        who.run("rooms.accept", json!({ "room": room })).await;
    };
    let write = async |text: &str, to: Value| {
        let args = json!({ "room": room, "text": text, "reply_to": to });
        alice.run("timeline.open", json!({ "room": room })).await;
        alice.run("timeline.send", args).await;
        alice
            .messages(room, text, |items| {
                find(items, text).is_some_and(|one| one["event"].is_string())
            })
            .await
    };
    join(&carol).await;
    let items = write("Before Bob", Value::Null).await;
    let old = find(&items, "Before Bob").unwrap()["event"].clone();

    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    between.set(move |request| {
        if request.contains("/event/") || request.contains("/context/") {
            seen.lock().unwrap().push(request.to_owned());
        }
        None
    });
    let invite = json!({ "room": room, "user": bob_id });
    alice.run("rooms.invite", invite).await;
    join(&bob).await;
    alice
        .until("Bob", "rooms.info", json!({ "room": room }), |info| {
            let people = info["people"].as_array().unwrap();
            people.iter().filter(|one| one["invited"] == false).count() == 3
        })
        .await;

    write("An answer to the old one", old.clone()).await;
    let items = write("A new one", Value::Null).await;
    let new = find(&items, "A new one").unwrap()["event"].clone();
    write("An answer to the new one", new).await;

    let items = bob
        .messages(room, "both answers", |items| {
            find(items, "An answer to the old one").is_some()
                && find(items, "An answer to the new one")
                    .is_some_and(|one| one["reply"]["content"]["text"] == "A new one")
        })
        .await;
    let first = &find(&items, "An answer to the old one").unwrap()["reply"];
    assert_eq!(first["event"], old);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(*asked.lock().unwrap(), [""; 0]);

    // A change brings all words of a message, also to whoever came after it.
    let name = json!({ "name": "Carola" });
    carol.run("account.set_profile", name).await;
    alice
        .until(
            "the new name",
            "rooms.info",
            json!({ "room": room }),
            |info| {
                let people = info["people"].as_array().unwrap();
                people.iter().any(|one| one["name"] == "Carola")
            },
        )
        .await;
    let new = find(&items, "A new one").unwrap()["event"].clone();
    for (event, newcomers) in [(&old, json!([bob_id])), (&new, Value::Null)] {
        let edit = json!({ "room": room, "event": event, "text": "Changed" });
        let answer = alice.run("timeline.edit", edit).await;
        assert_eq!(answer["newcomers"], newcomers);
    }
    // Somebody else came while the question stood there.
    let other = json!({ "room": room, "event": old, "text": "Fine", "also_to": ["@else:where"] });
    let answer = alice.run("timeline.edit", other).await;
    assert_eq!(answer["newcomers"], json!([bob_id]));
    let sure = json!({ "room": room, "event": old, "text": "Fine", "also_to": [bob_id] });
    alice.run("timeline.edit", sure).await;
    carol.sees(room, "Fine").await;
    carol.sees(room, "Changed").await;
}

/// Everyone in a chat can write the address of its files into a message of their own.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_only_with_the_message_it_came_with() {
    let Some(server) = server() else { return };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), carol) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob"),
        Anyone::new(&server)
    );
    let people = json!({ "name": "Crew", "people": [bob_id, carol.user] });
    let room = alice.run("rooms.start_group", people).await["room"].clone();
    let room = room.as_str().unwrap();
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"][0]["id"] == *room
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    carol.join(room).await;
    for one in [&alice, &bob] {
        one.until("everyone", "rooms.info", json!({ "room": room }), |info| {
            let people = info["people"].as_array().unwrap();
            people.iter().filter(|one| one["invited"] == false).count() == 3
        })
        .await;
        one.run("timeline.open", json!({ "room": room })).await;
    }
    alice
        .run(
            "timeline.send_file",
            json!({
                "room": room, "name": "pier.pdf", "mime": "application/pdf", "caption": "The pier",
                "data": STANDARD.encode(b"A picture".repeat(500)),
            }),
        )
        .await;
    let first = bob.sees(room, "The pier").await;
    let source = &first["file"]["source"];
    // It comes by itself. From then on the server doesn't have it any more.
    tokio::time::sleep(Duration::from_secs(3)).await;
    // Whoever describes it in another way gets it shown, and nobody would ever take that copy away.
    let mut anew = source.clone();
    anew["file"]["hashes"]["x"] = json!("AAAA");
    let anew = json!({ "source": anew });
    bob.run("media.get", anew.clone()).await;
    let forgotten = |request: &str| {
        let gone = json!({ "errcode": "M_NOT_FOUND", "error": "gone" });
        request.contains("/media/").then_some((404, gone))
    };
    between.set(forgotten);
    let is_here = async |who: &Device| {
        let got = who
            .engine
            .dispatch("media.get", json!({ "source": source }));
        got.await.is_ok()
    };
    assert!(is_here(&bob).await);
    let copy = bob.engine.dispatch("media.get", anew).await;
    assert!(copy.is_err(), "a copy that belongs to no message stays");

    let mut other_key = source["file"].clone();
    other_key["key"]["k"] = json!("A".repeat(43));
    for file in [&source["file"], &other_key] {
        let content = json!({
            "msgtype": "m.file", "body": "mine", "filename": "mine", "file": file,
            "info": { "size": 1_000_000_000 },
        });
        let event = carol.send(room, "m.room.message", content).await;
        let of = |items: &[Value], kind: &str| {
            let one = items.iter().find(|item| item["event"] == *event);
            one.is_some_and(|one| one["kind"] == kind)
        };
        bob.messages(room, "Carol's message", |items| of(items, "message"))
            .await;
        carol.delete(room, &event).await;
        bob.messages(room, "the deletion", |items| of(items, "deleted"))
            .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(is_here(&bob).await, "it went with Carol's message");
    }

    // Deletions that the server makes up: of someone who couldn't, and in Alice's own name. Her
    // app signs its deletions, and says so inside the encryption.
    let event = first["event"].clone();
    let proof = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
    // And one that says rightly which message it means, as the server can see that.
    let session = {
        use matrix_sdk::ruma::api::client::room::get_room_event::v3::Request;
        let message = Request::new(
            room.try_into().unwrap(),
            serde_json::from_value(event.clone()).unwrap(),
        );
        let message = carol.client.send(message).await.unwrap().event;
        message.get_field::<Value>("content").unwrap().unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let names: Vec<_> = (0..8).map(|number| format!("{session}:{number}")).collect();
    let named = format!(
        "io.github.orion2809.deletion.2:{} {}",
        "A".repeat(86),
        names.join(" ")
    );
    let mut number = 0;
    for (sender, reason) in [
        ("@nobody:pqc.localhost", None),
        (alice_id.as_str(), None),
        (alice_id.as_str(), Some(proof)),
        (alice_id.as_str(), Some(named)),
    ] {
        let answers = Arc::new(Mutex::new(0));
        let lies = answers.clone();
        number += 1;
        let invented = json!({ "pos": "0", "rooms": { room: { "timeline": [{
            "type": "m.room.redaction", "event_id": format!("$invented{number}"),
            "sender": sender, "origin_server_ts": 1_700_000_000_000_u64, "redacts": event,
            "content": { "redacts": event, "reason": reason },
        }] } } });
        between.set(move |request| {
            let mut lies = lies.lock().unwrap();
            if request.contains("/sync") && *lies < 6 {
                *lies += 1;
                return Some((200, invented.clone()));
            }
            forgotten(request)
        });
        // The app asks again only once the server has answered, and that it does when there's something new.
        let something = json!({ "room": room, "text": format!("Something new {number}") });
        alice.run("timeline.send", something).await;
        for _ in 0..60 {
            if *answers.lock().unwrap() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(
            *answers.lock().unwrap() > 0,
            "the server never said number {number}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        bob.sees(room, "The pier").await;
        assert!(
            is_here(&bob).await,
            "it went with a deletion that didn't count"
        );
    }

    // With its own message it goes.
    alice
        .run("timeline.delete", json!({ "room": room, "event": event }))
        .await;
    bob.messages(room, "the deletion", |items| {
        find(items, "The pier").is_none()
    })
    .await;
    for _ in 0..40 {
        if !is_here(&bob).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the file is still on the device");
}

/// The server passes a redaction on only from who may delete the message. It doesn't know what is said
/// inside the encryption, so this device has to look at that by itself, also for a message that it
/// hasn't got yet.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_deletes_what_someone_else_wrote_by_telling_it() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), carol) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob"),
        Anyone::new(&server)
    );
    let people = json!({ "name": "Crew", "people": [bob_id, carol.user] });
    let room = alice.run("rooms.start_group", people).await["room"].clone();
    let room = room.as_str().unwrap();
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"][0]["id"] == *room
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    carol.join(room).await;
    for one in [&alice, &bob] {
        one.until("everyone", "rooms.info", json!({ "room": room }), |info| {
            let people = info["people"].as_array().unwrap();
            people.iter().filter(|one| one["invited"] == false).count() == 3
        })
        .await;
        one.run("timeline.open", json!({ "room": room })).await;
    }
    // From then on Bob has Carol's key, so he can read what she tells as soon as it comes.
    let hello = json!({ "msgtype": "m.text", "body": "Hello" });
    carol.send(room, "m.room.message", hello).await;
    bob.sees(room, "Hello").await;
    bob.run("timeline.send", json!({ "room": room, "text": "Bye" }))
        .await;
    alice.sees(room, "Bye").await;

    between.set(|_| Some((502, json!({}))));
    // It ends the answer that is waiting for news.
    let last = json!({ "msgtype": "m.text", "body": "The last that he gets" });
    carol.send(room, "m.room.message", last).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "Noon at the pier" }),
        )
        .await;
    let event = alice.sees(room, "Noon at the pier").await["event"].clone();
    for number in 0..40 {
        let text = json!({ "msgtype": "m.text", "body": format!("Filler {number}") });
        carol.send(room, "m.room.message", text).await;
    }
    let proof = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
    let told = json!({ "event_id": event, "reason": proof });
    carol
        .send(room, "io.github.orion2809.deletion", told.clone())
        .await;
    carol
        .send(
            room,
            "m.room.message",
            json!({ "msgtype": "m.text", "body": "The last one" }),
        )
        .await;

    between.set(|_| None);
    bob.sees(room, "The last one").await;
    for _ in 0..20 {
        let shown = bob.run("timeline.open", json!({ "room": room })).await;
        if find(shown["items"].as_array().unwrap(), "Bye").is_some() {
            break;
        }
        bob.run("timeline.older", json!({ "room": room })).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bob.sees(room, "Noon at the pier").await;
    // And when it's here already.
    carol.send(room, "io.github.orion2809.deletion", told).await;
    carol
        .send(
            room,
            "m.room.message",
            json!({ "msgtype": "m.text", "body": "Now the last one" }),
        )
        .await;
    bob.sees(room, "Now the last one").await;
    bob.sees(room, "Noon at the pier").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_between_two_people() {
    let Some(server) = server() else { return };
    let ((alice, _, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    // By the whole address, while the server keeps his name from her.
    let found = alice.run("people.search", json!({ "query": bob_id })).await;
    assert_eq!(found["people"], json!([{ "user_id": bob_id }]));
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
    assert_eq!(
        reply["reply"]["content"]["text"],
        "MARKER meet at the harbour"
    );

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
    let name = alice.run("app.state", json!({})).await["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    keys_are_saved(&server, &token_of(&server, &name).await, 2).await;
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

    // Whoever copies the app's folder can read nothing without the key.
    for word in [
        "MARKER",
        &*bob_id,
        &*room,
        "mxc://",
        "\"k\":",
        "\"replaced\":",
    ] {
        assert_eq!(files_with(word, alice._dir.path()), [""; 0], "{word}");
    }
}

fn files_with(word: &str, folder: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_with(word, &path));
        } else {
            // Files come and go while the app runs.
            let bytes = std::fs::read(&path).unwrap_or_default();
            if bytes
                .windows(word.len())
                .any(|part| part == word.as_bytes())
            {
                found.push(path.display().to_string());
            }
        }
    }
    found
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

/// The question covers the whole app, so not everyone can ask it as often as they like.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_few_requests_to_compare_get_through_and_none_from_blocked_people() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    chat(&alice, &bob, &bob_id).await;
    let alice_id = alice.run("app.state", json!({})).await["user_id"].clone();
    let block = async |on: bool| {
        bob.run("people.block", json!({ "user": alice_id, "on": on }))
            .await;
        bob.until("the list", "people.blocked", json!({}), |list| {
            list["people"].as_array().unwrap().contains(&alice_id) == on
        })
        .await;
    };
    block(true).await;
    let mut events = bob.engine.events();
    let ask = async || {
        let asked = alice.run("trust.verify", json!({ "user": bob_id })).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        alice.run("trust.verify_cancel", asked).await;
    };
    let mut asked = || {
        let all = std::iter::from_fn(|| events.try_recv().ok());
        all.filter(|one| one.event == "trust.verification" && one.data["step"] == "asked")
            .count()
    };
    ask().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(asked(), 0, "somebody who is blocked got through");
    block(false).await;
    for _ in 0..7 {
        ask().await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(asked(), 5);
}

/// Bob gets a new identity while Alice still looks at the one before it.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_identity_that_was_shown_is_accepted() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let early = json!({ "room": room, "text": "Said too early" });
    bob.run("timeline.send", early).await;
    alice.sees(&room, "Said too early").await;
    let early = bob.sees(&room, "Said too early").await["event"].clone();
    let new_identity = async |before: Value| {
        bob.run("trust.start_over", json!({ "password": PASSWORD }))
            .await;
        // Without this it isn't finished, and starting over goes on with the same one.
        bob.run("trust.create_recovery", json!({})).await;
        let changed = alice
            .until(
                "the change",
                "trust.changed",
                json!({ "room": room }),
                |changed| {
                    changed["people"][0]["user"] == *bob_id
                        && changed["people"][0]["identity"] != before
                },
            )
            .await;
        changed["people"][0]["identity"].clone()
    };
    let shown = new_identity(Value::Null).await;
    let again = async || {
        let changed = alice.run("trust.changed", json!({ "room": room })).await;
        changed["people"][0]["again"].clone()
    };
    assert_eq!(again().await, false);
    let newer = new_identity(shown.clone()).await;
    assert_eq!(again().await, true);
    // Alice may come back to it much later, in an app that started again.
    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    alice.run("app.lock", json!({})).await;
    alice
        .run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    assert_eq!(again().await, true);
    alice
        .run(
            "trust.ask_again",
            json!({ "user": bob_id, "identity": newer }),
        )
        .await;
    assert_eq!(again().await, false);

    let refused = alice
        .engine
        .dispatch(
            "trust.accept_identity",
            json!({ "user": bob_id, "identity": shown }),
        )
        .await;
    assert_eq!(refused.unwrap_err().code, "changed_again");
    let message = json!({ "room": room, "text": "for Bob alone" });
    let unsent = alice
        .engine
        .dispatch("timeline.send", message.clone())
        .await;
    assert_eq!(unsent.unwrap_err().code, "identity_changed");
    // What Bob deletes meanwhile could be the server's doing. It goes once Alice accepted that identity.
    let deletion = json!({ "room": room, "event": early });
    bob.run("timeline.delete", deletion).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    alice.sees(&room, "Said too early").await;

    alice
        .run(
            "trust.accept_identity",
            json!({ "user": bob_id, "identity": newer }),
        )
        .await;
    alice.run("timeline.send", message).await;
    bob.sees(&room, "for Bob alone").await;
    alice
        .messages(&room, "the deletion", |items| {
            find(items, "Said too early").is_none()
        })
        .await;
}

/// What anyone gets from the server about a device.
async fn certificate(asker: &ByHand, user: &str, device: &str) -> Option<String> {
    let query = json!({ "device_keys": { user: [device] } });
    let answer = asker.ask("POST", "keys/query", query).await;
    let signatures = &answer["device_keys"][user][device]["signatures"][user];
    let name = format!("io.github.orion2809.certificate:{device}");
    signatures[name].as_str().map(str::to_owned)
}

/// Each approved device shows its certificate to everyone, one that isn't approved has none.
#[tokio::test(flavor = "multi_thread")]
async fn approved_devices_publish_a_certificate() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let asker = ByHand::new(&server, &bob_id).await;
    let id = async |device: &Device| {
        let state = device.run("app.state", json!({})).await;
        state["device_id"].as_str().unwrap().to_owned()
    };
    let published = async |device: &str| {
        for _ in 0..240 {
            if let Some(certificate) = certificate(&asker, &alice_id, device).await {
                return certificate;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("{device} has no certificate");
    };
    let phone = id(&alice).await;
    let first = published(&phone).await;
    assert_eq!(first.len(), 16_804);

    let laptop = Device::new().await;
    laptop
        .run(
            "account.login",
            json!({ "server": server, "username": alice_id, "password": PASSWORD }),
        )
        .await;
    let laptop_id = id(&laptop).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(certificate(&asker, &alice_id, &laptop_id).await, None);
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    published(&laptop_id).await;
    let state = laptop.run("app.state", json!({})).await;
    assert_eq!(state["protection"]["device_approved"], true);

    // It doesn't come again and again, and nothing else changed.
    let room = chat(&alice, &bob, &bob_id).await;
    for (from, to, text) in [(&alice, &bob, "there"), (&bob, &laptop, "and back")] {
        from.run("timeline.send", json!({ "room": room, "text": text }))
            .await;
        assert_eq!(to.sees(&room, text).await["warning"], Value::Null);
    }
    assert_eq!(certificate(&asker, &alice_id, &phone).await, Some(first));
}

/// An account that the server shows without an identity: the app closed while it was made, or the
/// server hides it. Signing in changes nothing about it until the user says so.
#[tokio::test(flavor = "multi_thread")]
async fn signing_in_makes_no_new_identity_by_itself() {
    let Some(server) = server() else { return };
    let username = format!(
        "unfinished{:x}",
        u32::from_be_bytes(random_secret()[..4].try_into().unwrap())
    );
    let made = matrix_sdk::reqwest::Client::new()
        .post(format!("{server}/_matrix/client/v3/register"))
        .body(
            json!({
                "username": username, "password": PASSWORD, "auth": { "type": "m.login.dummy" },
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert!(made.status().is_success());

    let device = Device::new().await;
    let state = device
        .run(
            "account.login",
            json!({ "server": server, "username": username, "password": PASSWORD }),
        )
        .await;
    assert_eq!(state["phase"], "needs_approval");
    assert_eq!(state["protection"]["identity"], false);
    let state = device.run("trust.look_again", json!({})).await;
    assert_eq!(state["protection"]["identity"], false);

    device
        .run("trust.start_over", json!({ "password": PASSWORD }))
        .await;
    let state = device.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "needs_recovery");
    assert_eq!(state["protection"]["identity"], true);
}

fn ended(soft_logout: bool) -> Option<(u16, Value)> {
    let answer = json!({
        "errcode": "M_UNKNOWN_TOKEN", "error": "Unknown", "soft_logout": soft_logout,
    });
    Some((401, answer))
}

/// The same, and the server doesn't have the device any more either.
fn removed(request: &str) -> Option<(u16, Value)> {
    if request.contains("/_nacre/device") {
        return Some((200, json!({ "there": false })));
    }
    ended(false)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_ends_for_now_keeps_what_the_device_holds() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((mut alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "still here" }),
        )
        .await;
    alice.sees(&room, "still here").await;
    let device = alice.run("app.state", json!({})).await["device_id"].clone();

    // The server ends the session, but says that the device may sign in again.
    between.set(|request| {
        (!request.ends_with("/login"))
            .then(|| ended(true))
            .flatten()
    });
    alice
        .event("app.state", |state| state["phase"] == "needs_password")
        .await;
    let closed = alice
        .engine
        .dispatch("timeline.open", json!({ "room": room }))
        .await;
    assert_eq!(closed.unwrap_err().code, "signed_out");
    // It stays closed when the app starts again.
    let state = alice.run("app.start", json!({})).await;
    assert_eq!(state["phase"], "needs_password");

    between.set(|_| None);
    let wrong = alice
        .engine
        .dispatch("account.sign_in_again", json!({ "password": "not this" }))
        .await;
    assert_eq!(wrong.unwrap_err().code, "wrong_password");
    // The server lets them into another account. Everything would go there from then on.
    let (other, same) = (bob_id.clone(), device.clone());
    between.set(move |request| {
        let answer = json!({ "user_id": other, "device_id": same, "access_token": "theirs" });
        request.ends_with("/login").then_some((200, answer))
    });
    let elsewhere = alice
        .engine
        .dispatch("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;
    assert_eq!(elsewhere.unwrap_err().code, "server");
    between.set(|_| None);
    let state = alice
        .run("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;
    assert_eq!(state["phase"], "ready");
    assert_eq!(state["device_id"], device);
    alice.sees(&room, "still here").await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "back again" }),
        )
        .await;
    bob.sees(&room, "back again").await;

    // Said once that it's over for good, and once that it isn't.
    between.set(|request| ended(request.contains("/whoami")));
    alice
        .event("app.state", |state| state["phase"] == "needs_password")
        .await;
    // Now it's sure.
    // The file that would say that the server was put back from a copy is simply not there.
    between.set(|request| removed(request).filter(|_| !request.contains("/nacre/restored")));
    alice.run("app.start", json!({})).await;
    alice.event("account.signed_out_by_server", |_| true).await;
    alice
        .event("app.state", |state| state["phase"] == "signed_out")
        .await;
}

/// The server's disk broke, and it runs again with the copy of last night. It knows none of today's
/// sessions, and says the same about them as about a device that was removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_was_put_back_clears_no_device() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((mut alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let device = alice.run("app.state", json!({})).await["device_id"].clone();
    let room = chat(&alice, &bob, &bob_id).await;
    let message = json!({ "room": room, "text": "from today" });
    alice.run("timeline.send", message).await;
    alice.sees(&room, "from today").await;

    let now = || {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        since.unwrap().as_millis() as u64
    };
    let after = |restored: Option<(u16, Value)>| {
        move |request: &str| {
            if request.contains("/nacre/restored") {
                return restored.clone();
            }
            (!request.ends_with("/login"))
                .then(|| removed(request))
                .flatten()
        }
    };
    // While nobody can say whether that happened, nothing goes.
    between.set(after(Some((502, json!({})))));
    alice
        .event("app.state", |state| state["phase"] == "needs_password")
        .await;
    let restored = now();
    between.set(after(Some((200, json!(restored)))));
    alice.run("app.start", json!({})).await;
    tokio::time::sleep(Duration::from_secs(32)).await;
    let state = alice.run("app.start", json!({})).await;
    assert_eq!(state["phase"], "needs_password");

    between.set(|_| None);
    let state = alice
        .run("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;
    assert_eq!(state["phase"], "ready");
    alice.sees(&room, "from today").await;

    // The copy is from before this device was there, so its keys have to get to the server again.
    let hand = ByHand::new(&server, &alice_id).await;
    hand.remove_device(device.as_str().unwrap()).await;
    between.set(|request| {
        request
            .contains("/nacre/restored")
            .then(|| (200, json!(u64::MAX)))
    });
    alice
        .event("app.state", |state| state["phase"] == "needs_password")
        .await;
    alice
        .run("account.sign_in_again", json!({ "password": PASSWORD }))
        .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    let known = async || {
        let keys = json!({ "device_keys": { &alice_id: [&device] } });
        let answer = hand.ask("POST", "keys/query", keys).await;
        answer["device_keys"][&alice_id][device.as_str().unwrap()]["signatures"][&alice_id]
            .as_object()
            .is_some_and(|signatures| signatures.len() == 3)
    };
    assert!(
        known().await,
        "its keys, with the signature that approves it and its certificate"
    );
    let message = json!({ "room": room, "text": "for every device" });
    bob.run("timeline.send", message).await;
    alice.sees(&room, "for every device").await;

    // Whoever is removed after that is removed.
    between.set(after(Some((200, json!(restored)))));
    alice.event("account.signed_out_by_server", |_| true).await;
    alice
        .event("app.state", |state| state["phase"] == "signed_out")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_password_signs_other_devices_out_only_if_asked() {
    let Some(server) = server() else { return };
    let (phone, user, recovery) = register(&server, "alice").await;
    let mut laptop = Device::new().await;
    laptop
        .run(
            "account.login",
            json!({ "server": server, "username": user, "password": PASSWORD }),
        )
        .await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;

    let new = "another horse battery 43";
    phone
        .run(
            "account.change_password",
            json!({ "old": PASSWORD, "new": new }),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    laptop.run("account.profile", json!({})).await;
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");

    phone
        .run(
            "account.change_password",
            json!({ "old": new, "new": PASSWORD, "sign_out_others": true }),
        )
        .await;
    laptop.event("account.signed_out_by_server", |_| true).await;
    phone.run("account.profile", json!({})).await;
}

/// Someone who finds the app open can't turn its lock off or take a recovery key with them.
#[tokio::test(flavor = "multi_thread")]
async fn the_lock_and_the_recovery_key_need_their_owner() {
    let Some(server) = server() else { return };
    let (alice, _, first) = register(&server, "alice").await;
    let refused = async |command: &str, args: Value| {
        let answer = alice.engine.dispatch(command, args).await;
        answer.unwrap_err().code
    };
    let nothing = || json!({});

    assert_eq!(
        refused("trust.create_recovery", nothing()).await,
        "needs_proof"
    );
    assert_eq!(
        refused("account.prove", json!({ "password": "not this" })).await,
        "wrong_password"
    );
    assert_eq!(
        refused("trust.create_recovery", nothing()).await,
        "needs_proof"
    );
    alice
        .run("account.prove", json!({ "password": PASSWORD }))
        .await;
    let second = alice.run("trust.create_recovery", nothing()).await["recovery_key"].clone();
    assert_ne!(second, *first);
    // Once for each key.
    assert_eq!(
        refused("trust.create_recovery", nothing()).await,
        "needs_proof"
    );

    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    for passcode in [Value::Null, json!("3141592")] {
        let without = json!({ "passcode": passcode });
        assert_eq!(refused("app.set_passcode", without).await, "wrong_passcode");
        let wrong = json!({ "passcode": passcode, "current": "1111111" });
        assert_eq!(refused("app.set_passcode", wrong).await, "wrong_passcode");
    }
    // The passcode belongs to this device and not to the account.
    assert_eq!(
        refused("account.prove", json!({ "passcode": "2718281" })).await,
        "needs_proof"
    );
    assert_eq!(
        refused("trust.create_recovery", nothing()).await,
        "needs_proof"
    );
    alice
        .run("account.prove", json!({ "password": PASSWORD }))
        .await;
    alice.run("trust.create_recovery", nothing()).await;
    let off = json!({ "passcode": null, "current": "2718281" });
    alice.run("app.set_passcode", off).await;
    assert_eq!(
        alice.run("app.state", nothing()).await["has_passcode"],
        false
    );
}

/// What the server says to a request of a user, without the engine.
async fn ask(server: &str, token: &str, path: &str) -> (u16, Value) {
    let answer = matrix_sdk::reqwest::Client::new()
        .get(format!("{server}/_matrix/client/v3{path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    (
        status,
        serde_json::from_str(&answer.text().await.unwrap()).unwrap(),
    )
}

/// The keys reach the backup a moment after it's there, on a busy computer a longer one.
async fn keys_are_saved(server: &str, token: &str, how_many: u64) {
    for _ in 0..60 {
        let (_, backup) = ask(server, token, "/room_keys/version").await;
        if backup["count"].as_u64().unwrap_or(0) >= how_many {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("the backup has too few keys");
}

/// Sign in without the engine.
async fn token_of(server: &str, user: &str) -> String {
    let login = json!({
        "type": "m.login.password", "password": PASSWORD,
        "identifier": { "type": "m.id.user", "user": user },
    });
    let answer = matrix_sdk::reqwest::Client::new()
        .post(format!("{server}/_matrix/client/v3/login"))
        .body(login.to_string())
        .send()
        .await
        .unwrap();
    let answer: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
    answer["access_token"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_makes_a_new_backup() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, recovery), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    let laptop = Device::new().await;
    laptop.run("account.login", sign_in.clone()).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let room = chat(&alice, &bob, &bob_id).await;
    bob.run("timeline.send", json!({ "room": room, "text": "before" }))
        .await;
    alice.sees(&room, "before").await;

    let token = &token_of(&server, &alice_id).await;
    let (_, old) = ask(&server, token, "/room_keys/version").await;
    let old_version = format!("/room_keys/version/{}", old["version"].as_str().unwrap());

    // The upload to the new backup fails. The old one stays as long as that.
    let refuse = |what: &'static str| {
        move |request: &str| {
            request.starts_with(what).then(|| {
                let answer = json!({ "errcode": "M_FORBIDDEN", "error": "Not now" });
                (403, answer)
            })
        }
    };
    let owner = json!({ "password": PASSWORD });
    alice.run("account.prove", owner.clone()).await;
    between.set(refuse("PUT /_matrix/client/v3/room_keys/keys"));
    alice.run("trust.create_recovery", json!({})).await;
    let (_, new) = ask(&server, token, "/room_keys/version").await;
    assert_ne!(new["version"], old["version"]);
    assert_ne!(new["auth_data"], old["auth_data"]);
    assert_eq!(ask(&server, token, &old_version).await.0, 200);

    // It goes on when the app is opened again, and then the old one goes.
    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    alice.run("app.lock", json!({})).await;
    between.set(|_| None);
    alice
        .run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    for _ in 0..80 {
        if ask(&server, token, &old_version).await.0 == 404 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(ask(&server, token, &old_version).await.0, 404);

    // The other device has the new key as well, and adds what it gets.
    laptop
        .until("the new backup", "trust.protection", json!({}), |now| {
            now["backup"] == true
        })
        .await;

    // Stopped before the new version is there: trying again works.
    alice.run("account.prove", owner).await;
    between.set(refuse("POST /_matrix/client/v3/room_keys/version"));
    let stopped = alice
        .engine
        .dispatch("trust.create_recovery", json!({}))
        .await;
    assert_eq!(stopped.unwrap_err().code, "recovery");
    between.set(|_| None);
    let newest = alice.run("trust.create_recovery", json!({})).await["recovery_key"].clone();
    let (status, last) = ask(&server, token, "/room_keys/version").await;
    assert_eq!(status, 200);
    let last_version = last["version"].clone();
    assert_ne!(last_version, new["version"]);
    keys_are_saved(&server, token, 1).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        laptop.run("trust.protection", json!({})).await["backup"],
        true
    );

    let phone = Device::new().await;
    phone.run("account.login", sign_in).await;
    let refused = phone
        .engine
        .dispatch("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    assert_eq!(refused.unwrap_err().code, "other_recovery_key");
    let answer = phone
        .run("trust.unlock_recovery", json!({ "recovery_key": newest }))
        .await;
    // A chat that needs its key sooner fetches it itself, and then it isn't counted here.
    assert_eq!(answer["locked"], false);
    phone
        .until("the chat", "rooms.list", json!({}), |list| {
            !list["rooms"].as_array().unwrap().is_empty()
        })
        .await;
    phone.sees(&room, "before").await;
}

/// Whatever the server does with what it keeps, the screen for the recovery key gives an answer.
#[tokio::test(flavor = "multi_thread")]
async fn the_recovery_key_opens_or_says_why_not() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (_alice, user, recovery) = register(&server, "alice").await;
    let laptop = Device::new().await;
    let sign_in = json!({ "server": between.address, "username": user, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;

    let key = json!({ "recovery_key": recovery });
    between.set(|request| {
        let broken = json!({ "errcode": "M_UNKNOWN", "error": "Broken" });
        request
            .contains("/account_data/m.secret_storage")
            .then_some((500, broken))
    });
    let unanswered = laptop
        .engine
        .dispatch("trust.unlock_recovery", key.clone())
        .await;
    assert_eq!(unanswered.unwrap_err().code, "server");

    // Too busy just for the backup. The key isn't asked for again once the device is approved, so
    // that isn't the moment for it.
    for part in [
        "/room_keys/version",
        "/account_data/io.github.orion2809.megolm_backup",
    ] {
        between.set(move |request| {
            let busy = json!({ "errcode": "M_UNKNOWN", "error": "Not now" });
            request.contains(part).then_some((400, busy))
        });
        let busy = laptop
            .engine
            .dispatch("trust.unlock_recovery", key.clone())
            .await;
        assert_eq!(busy.unwrap_err().code, "server", "{part}");
        let state = laptop.run("app.state", json!({})).await;
        assert_eq!(state["phase"], "needs_approval", "{part}");
    }
    between.set(|_| None);
    let answer = laptop.run("trust.unlock_recovery", key.clone()).await;
    assert_eq!(answer["locked"], false, "{answer}");

    // The server swapped the backup: the device is approved, and the person hears what's missing.
    let tablet = Device::new().await;
    let sign_in = json!({ "server": between.address, "username": user, "password": PASSWORD });
    tablet.run("account.login", sign_in).await;
    between.set(|request| {
        let other = json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": { "public_key": "YWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWE" },
            "count": 1, "etag": "1", "version": "77",
        });
        let backup = request.contains("/room_keys/version");
        backup.then_some((200, other))
    });
    let answer = tablet.run("trust.unlock_recovery", key).await;
    assert_eq!(answer["locked"], true, "{answer}");
    let state = tablet.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "ready");
}

/// This device lacks the key that signs other people, so comparing pictures can't verify anyone.
#[tokio::test(flavor = "multi_thread")]
async fn comparing_emoji_without_a_signature_is_no_success() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((phone, user, recovery), (mut bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    chat(&phone, &bob, &bob_id).await;
    let mut laptop = Device::new().await;
    let sign_in = json!({ "server": between.address, "username": user, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    between.set(|request| {
        let missing = json!({ "errcode": "M_NOT_FOUND", "error": "Not here" });
        request
            .contains("m.cross_signing.user_signing")
            .then_some((404, missing))
    });
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    between.set(|_| None);

    let flow = laptop.run("trust.verify", json!({ "user": bob_id })).await["flow"].clone();
    let asked = bob
        .event("trust.verification", |e| e["step"] == "asked")
        .await;
    let theirs = json!({ "flow": asked["flow"] });
    bob.run("trust.verify_accept", theirs.clone()).await;
    laptop
        .event("trust.verification", |e| e["step"] == "compare")
        .await;
    bob.event("trust.verification", |e| e["step"] == "compare")
        .await;
    laptop
        .run("trust.verify_match", json!({ "flow": flow }))
        .await;
    bob.run("trust.verify_match", theirs).await;
    let end = laptop
        .event("trust.verification", |e| {
            e["step"] == "done" || e["step"] == "unsigned"
        })
        .await;
    assert_eq!(end["step"], "unsigned");
}

/// A command that is still busy when the app is locked says nothing about what it found.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_answers_after_the_lock() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (alice, _, _) = register(&between.address, "alice").await;
    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    between.set(|request| {
        if request.ends_with("/devices") {
            std::thread::sleep(Duration::from_secs(2));
        }
        None
    });
    let engine = alice.engine.clone();
    let busy = tokio::spawn(async move { engine.dispatch("trust.devices", json!({})).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    alice.run("app.lock", json!({})).await;
    assert_eq!(busy.await.unwrap().unwrap_err().code, "locked");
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
    assert_eq!(
        (&ring["video"], &ring["call"]),
        (&json!(true), &started["call"])
    );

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
    // Which of its own keys is the newer one, a device has to know when it connects anew.
    assert!(used["made"].as_u64().unwrap() > started["made"].as_u64().unwrap());
    assert!(got["made"].is_null());
    let ticket = alice.run("calls.ticket", json!({})).await;
    assert_eq!(
        (&ticket["key"], &ticket["made"]),
        (&used["key"], &used["made"])
    );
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
    // Alice has spoken with that key while nobody else was there. Whoever comes now gets another one.
    let mut carol = carol;
    carol.events = carol.engine.events();
    carol.run("calls.join", json!({ "room": room })).await;
    let got = carol
        .event("calls.key", |e| fresh_key(e, alices).is_some())
        .await;
    assert_ne!(
        fresh_key(&got, alices).unwrap().1,
        newest,
        "Carol could open what was said before she came"
    );
    carol.run("calls.leave", json!({})).await;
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
    let between = Between::new(&server).await;
    let ((alice, _, _), (mut bob, bob_id, _), (carol, carol_id, _), (dave, dave_id, _)) = tokio::join!(
        register(&between.address, "alice"),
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

    // The server keeps back the news of it. This device knows whom it removed.
    between.set(|request| request.contains("/sync").then(|| (502, json!({}))));
    let last = json!({ "room": room, "text": "This ends the answer that is waiting" });
    dave.run("timeline.send", last).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    alice
        .run("rooms.remove", json!({ "room": room, "user": bob_id }))
        .await;
    let first = new_key(Duration::from_secs(6)).await;
    let first = first.expect("no new key after Bob was removed");
    between.set(|_| None);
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
    let mut events = bob.engine.events();
    // Alice calls, and hangs up when it rang or after this many seconds.
    let mut rings = async |seconds: u64| {
        alice.run("calls.join", json!({ "room": room })).await;
        let ring = async { while events.recv().await.unwrap().event != "calls.ringing" {} };
        let rang = timeout(Duration::from_secs(seconds), ring).await.is_ok();
        alice.run("calls.leave", json!({})).await;
        rang
    };

    // Bob's phone was off, and the call is over when it comes back.
    bob.run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    bob.run("app.lock", json!({})).await;
    rings(1).await;
    bob.run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    let mut late = bob.engine.events();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let late = std::iter::from_fn(|| late.try_recv().ok());
    assert!(
        !late.into_iter().any(|event| event.event == "calls.ringing"),
        "it rang for a call that was over"
    );

    assert!(rings(20).await, "a real call");
    let block = async |on: bool| {
        bob.run("people.block", json!({ "user": alice_id, "on": on }))
            .await;
        bob.until("the list", "people.blocked", json!({}), |list| {
            list["people"].as_array().unwrap().is_empty() != on
        })
        .await;
    };
    block(true).await;
    assert!(!rings(4).await, "someone who is blocked rang");

    // The sixth call within a minute, blocked ones aside, stays silent.
    block(false).await;
    for _ in 0..3 {
        assert!(rings(20).await, "not blocked any more");
    }
    assert!(!rings(4).await, "it rang too often");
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
        &format!(
            "rooms/{room}/state/org.matrix.msc3401.call.member/_{bob_id}_{}_m.call",
            hand.device
        ),
        json!({
            "device_id": hand.device, "created_ts": hour_ago, "io.github.orion2809.call": "another",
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

/// Blocking hides what someone wrote. It must not cost anyone their history, and is undone at once.
#[tokio::test(flavor = "multi_thread")]
async fn blocking_someone_hides_their_messages_and_keeps_everything() {
    let Some(server) = server() else { return };
    let ((mut alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let say = async |who: &Device, text: &str, reply_to: &Value| {
        let args = json!({ "room": room, "text": text, "reply_to": reply_to });
        who.run("timeline.send", args).await;
    };
    say(&alice, "Mine before", &Value::Null).await;
    bob.sees(&room, "Mine before").await;
    say(&bob, "Something rude", &Value::Null).await;
    let rude = alice.sees(&room, "Something rude").await;
    say(&alice, "Mine after", &rude["event"]).await;
    alice.sees(&room, "Mine after").await;
    say(&bob, "Something rude again", &Value::Null).await;
    alice.sees(&room, "Something rude again").await;
    let found = |list: &Value| !list["results"].as_array().unwrap().is_empty();
    let query = json!({ "query": "rude" });
    alice
        .until("the words", "timeline.search", query.clone(), found)
        .await;
    let preview = |list: &Value| {
        let rooms = list["rooms"].as_array().unwrap();
        let chat = rooms.iter().find(|chat| chat["id"] == *room).unwrap();
        chat["preview"]["content"].clone()
    };

    let block = |on: bool| json!({ "user": bob_id, "on": on });
    alice.run("people.block", block(true)).await;
    // The open chat changes by itself.
    alice
        .event("timeline.changes", |data| {
            data["changes"][0]["op"] == "reset" && !data.to_string().contains("rude")
        })
        .await;
    let items = alice
        .messages(&room, "his messages gone", |items| {
            find(items, "Something rude").is_none()
        })
        .await;
    assert!(find(&items, "Mine before").is_some());
    let after = find(&items, "Mine after").unwrap();
    assert_eq!(after["reply"]["content"]["kind"], "blocked");
    assert!(!json!(items).to_string().contains("rude"));
    alice
        .until("no preview", "rooms.list", json!({}), |list| {
            preview(list)["kind"] == "blocked"
        })
        .await;
    assert!(!found(&alice.run("timeline.search", query.clone()).await));

    alice.run("people.block", block(false)).await;
    alice.sees(&room, "Something rude").await;
    alice.sees(&room, "Something rude again").await;
    alice.sees(&room, "Mine before").await;
    assert!(found(&alice.run("timeline.search", query).await));
}

/// Whoever is taken out of a group keeps what was said there until then, and can find it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_stays_to_be_read_when_someone_else_ends_it() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let promise = json!({ "room": room, "text": "I promise" });
    alice.run("timeline.send", promise).await;
    bob.sees(&room, "I promise").await;
    // An invitation that is taken back leaves nothing.
    let other = json!({ "name": "Other crew", "people": [bob_id] });
    let other = alice.run("rooms.start_group", other).await["room"].clone();
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"].as_array().unwrap().len() == 2
    })
    .await;
    for room in [&json!(room), &other] {
        alice
            .run("rooms.remove", json!({ "room": room, "user": bob_id }))
            .await;
    }

    let list = bob
        .until("the end", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms.len() == 1 && rooms[0]["over"] == true
        })
        .await;
    assert_eq!(list["rooms"][0]["id"], *room);
    assert_eq!(list["rooms"][0]["unread"], 0);
    let query = json!({ "query": "promise" });
    let found = bob
        .until("the words", "timeline.search", query, |found| {
            !found["results"].as_array().unwrap().is_empty()
        })
        .await;
    assert_eq!(found["results"][0]["room"], *room);
    bob.sees(&room, "I promise").await;
    let answer = json!({ "room": room, "text": "Really?" });
    let refused = bob.engine.dispatch("timeline.send", answer).await;
    assert_eq!(refused.unwrap_err().code, "removed");

    // Until Bob deletes it. A chat that someone leaves by themselves goes at once.
    for (one, id) in [(&bob, &room), (&carol, &room)] {
        one.run("rooms.leave", json!({ "room": id })).await;
        one.until("nothing", "rooms.list", json!({}), |list| {
            list["rooms"].as_array().unwrap().is_empty()
        })
        .await;
    }
}

/// The server alone can't take a chat away from a device: that may have the only copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_that_the_server_denies_stays_to_be_read() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let say = |text: &str| json!({ "room": room, "text": text });
    alice.run("timeline.send", say("Remember this")).await;
    bob.sees(&room, "Remember this").await;

    between.set(|request| {
        if request.contains("/joined_rooms") {
            return Some((200, json!({ "joined_rooms": [] })));
        }
        let member = request.contains("/state/m.room.member/");
        let no = json!({ "errcode": "M_FORBIDDEN", "error": "You're not in it" });
        member.then_some((403, no))
    });
    let crew = json!({ "name": "Crew", "people": [] });
    // Any news about who is in which chat makes the device look.
    bob.run("rooms.start_group", crew).await;
    let mine = |list: &Value| {
        let rooms = list["rooms"].as_array().unwrap();
        rooms.iter().find(|one| one["id"] == *room).cloned()
    };
    bob.until("the end", "rooms.list", json!({}), |list| {
        mine(list).is_none_or(|one| one["over"] == true)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let list = bob.run("rooms.list", json!({})).await;
    assert!(mine(&list).is_some(), "the server took the chat away");
    bob.sees(&room, "Remember this").await;
    let found = bob
        .run("timeline.search", json!({ "query": "remember" }))
        .await;
    assert_eq!(found["results"][0]["room"], *room);

    // The server comes to its senses, and the chat goes on.
    between.set(|_| None);
    alice.run("timeline.send", say("Still here?")).await;
    bob.until("the chat", "rooms.list", json!({}), |list| {
        mine(list).is_some_and(|one| one["over"] == false)
    })
    .await;
    bob.sees(&room, "Still here?").await;
    bob.run("timeline.send", say("Yes")).await;
    alice.sees(&room, "Yes").await;
}

/// The server turns a chat into an invitation, and then says that it was declined.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_isnt_taken_for_an_old_invitation() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let text = json!({ "room": room, "text": "Remember this" });
    alice.run("timeline.send", text).await;
    bob.sees(&room, "Remember this").await;

    let member = |sender: &str, membership: &str| {
        json!([{
            "type": "m.room.member", "state_key": bob_id, "sender": sender,
            "event_id": format!("${membership}"), "origin_server_ts": 1_700_000_000_000_u64,
            "content": { "membership": membership },
        }])
    };
    let mut left = member(&bob_id, "leave");
    left[0]["unsigned"] = json!({});
    let answers = [
        json!({ "invite_state": member(&alice_id, "invite") }),
        json!({ "required_state": left, "timeline": [] }),
    ];
    let answers = answers.map(|answer| json!({ "pos": "0", "rooms": { &room: answer } }));
    // Two connections ask for news, one faster than the other. So it goes by time.
    let first = Mutex::new(None);
    between.set(move |request| {
        if request.contains("/joined_rooms") {
            return Some((200, json!({ "joined_rooms": [] })));
        }
        if !request.contains("/sync") {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
        let since = first
            .lock()
            .unwrap()
            .get_or_insert_with(std::time::Instant::now)
            .elapsed()
            .as_millis();
        let answer = answers.get(usize::try_from(since / 2000).unwrap());
        answer.map(|answer| (200, answer.clone()))
    });
    // The request that waits at the server already is answered by it, at the latest after half a
    // minute. This is sooner.
    let text = json!({ "room": room, "text": "And this" });
    alice.run("timeline.send", text).await;
    let mine = |list: &Value| {
        let rooms = list["rooms"].as_array().unwrap();
        rooms.iter().find(|one| one["id"] == *room).cloned()
    };
    let list = bob
        .until("the end", "rooms.list", json!({}), |list| {
            mine(list).is_none_or(|one| one["over"] == true)
        })
        .await;
    assert!(mine(&list).is_some(), "the chat is hidden");
    tokio::time::sleep(Duration::from_secs(8)).await;
    let list = bob.run("rooms.list", json!({})).await;
    assert!(mine(&list).is_some(), "the server took the chat away");
    bob.sees(&room, "Remember this").await;
}

/// Deleting a chat takes everything that belongs to it, from all devices of the one who does.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_chat_goes_from_all_own_devices_with_its_files() {
    let Some(server) = server() else { return };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let between = Between::new(&server).await;
    let ((alice, _, _), (phone, bob_id, recovery), laptop) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob"),
        Device::new()
    );
    let login = json!({ "server": between.address, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", login).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let gone = chat(&alice, &phone, &bob_id).await;
    let stays = group(&alice, &[(&phone, &bob_id)]).await;
    let mut files = Vec::new();
    for room in [&gone, &stays] {
        let picture = json!({
            "room": room, "name": "pier.png", "mime": "image/png", "width": 40, "height": 30,
            "data": STANDARD.encode(room.repeat(200)), "caption": "The pier",
        });
        alice.run("timeline.send_file", picture).await;
        laptop
            .until("the chat", "rooms.list", json!({}), |list| {
                let rooms = list["rooms"].as_array().unwrap();
                rooms.iter().any(|one| one["id"] == **room)
            })
            .await;
        for one in [&phone, &laptop] {
            files.push(one.sees(room, "The pier").await["file"]["source"].clone());
        }
    }
    // They come by themselves. From then on the server doesn't have them any more.
    tokio::time::sleep(Duration::from_secs(4)).await;
    between.set(|request| {
        let gone = json!({ "errcode": "M_NOT_FOUND", "error": "gone" });
        request.contains("/media/").then_some((404, gone))
    });
    let is_here = async |who: &Device, file: &Value| {
        let got = who.engine.dispatch("media.get", json!({ "source": file }));
        got.await.is_ok()
    };
    // How many chats have an index. Its folder doesn't say which one.
    let words = |who: &Device| {
        let all = std::fs::read_dir(who._dir.path().join("search")).unwrap();
        let all = all.map(|one| one.unwrap().file_name().into_string().unwrap());
        let all: Vec<_> = all.filter(|name| name.starts_with('!')).collect();
        assert!(!all.contains(&gone) && !all.contains(&stays), "{all:?}");
        all.len()
    };
    for one in [&phone, &laptop] {
        assert!(is_here(one, &files[0]).await && is_here(one, &files[2]).await);
        let found = one.run("timeline.search", json!({ "query": "pier" })).await;
        assert_eq!(found["results"].as_array().unwrap().len(), 2);
        assert_eq!(words(one), 2);
    }

    let mute = json!({ "room": gone, "on": true });
    phone.run("rooms.mute", mute).await;
    phone.run("rooms.leave", json!({ "room": gone })).await;
    for one in [&phone, &laptop] {
        one.until("one chat", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms.len() == 1 && rooms[0]["id"] == *stays
        })
        .await;
        // On a busy computer the list is faster than the disk.
        for _ in 0..20 {
            if !is_here(one, &files[0]).await && words(one) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(!is_here(one, &files[0]).await, "the picture is still here");
        assert_eq!(words(one), 1, "its words are still here");
        assert!(is_here(one, &files[2]).await);
    }

    // Answers that were still on their way don't bring it back.
    tokio::time::sleep(Duration::from_secs(4)).await;
    for one in [&phone, &laptop] {
        let list = one.run("rooms.list", json!({})).await;
        assert_eq!(list["rooms"].as_array().unwrap().len(), 1);
    }

    // Nor does the account say on the server that there was one.
    let token = token_of(&server, &bob_id).await;
    let direct = format!("/user/{bob_id}/account_data/m.direct");
    for about in ["/pushrules/", direct.as_str()] {
        let (_, about) = ask(&server, &token, about).await;
        assert!(!about.to_string().contains(&gone), "{about}");
    }

    // With its keys someone could still open what the server may have kept.
    let (_, backup) = ask(&server, &token, "/room_keys/version").await;
    let version = backup["version"].as_str().unwrap();
    let all = format!("/room_keys/keys?version={version}");
    let mut left = 1;
    for _ in 0..40 {
        let (_, all) = ask(&server, &token, &all).await;
        let keys = |room: &str| {
            all["rooms"][room]["sessions"]
                .as_object()
                .map_or(0, |all| all.len())
        };
        assert!(keys(&stays) > 0, "the other chat lost its keys");
        left = keys(&gone);
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(left, 0, "its keys are still in the backup");

    // Nor is there what was never sent, if somebody asks this person back.
    let draft = json!({ "room": stays, "text": "Don't tell them" });
    phone.run("timeline.save_draft", draft).await;
    phone.run("rooms.leave", json!({ "room": stays })).await;
    let back = json!({ "room": stays, "user": bob_id });
    alice.run("rooms.invite", back).await;
    phone
        .until("the invite", "rooms.list", json!({}), |list| {
            list["rooms"].as_array().unwrap().len() == 1
        })
        .await;
    phone.run("rooms.accept", json!({ "room": stays })).await;
    let open = phone.run("timeline.open", json!({ "room": stays })).await;
    assert_eq!(open["draft"], Value::Null, "an old draft is back");
}

/// The news of a removal takes a moment, and the server could keep it back. What is sent meanwhile
/// already has a key that whoever was removed doesn't have.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_person_or_device_has_no_key_for_the_next_message() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let laptop = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let token = token_of(&server, &bob_id).await;
    let mut keys = Vec::new();
    for text in ["for all", "without Carol", "without the laptop"] {
        match text {
            "without Carol" => {
                let out = json!({ "room": room, "user": carol_id });
                alice.run("rooms.remove", out).await;
            }
            "without the laptop" => {
                let laptop = laptop.run("app.state", json!({})).await["device_id"].clone();
                let out = json!({ "device": laptop, "password": PASSWORD });
                alice.run("trust.remove_device", out).await;
            }
            _ => (),
        }
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        let event = bob.sees(&room, text).await["event"].clone();
        if text != "without the laptop" {
            laptop.sees(&room, text).await;
        }
        let event = event.as_str().unwrap();
        let (_, sent) = ask(&server, &token, &format!("/rooms/{room}/event/{event}")).await;
        keys.push(sent["content"]["session_id"].as_str().unwrap().to_owned());
    }
    assert_ne!(keys[0], keys[1], "Carol has the key");
    assert_ne!(keys[1], keys[2], "the laptop has the key");
}

/// Everyone who is in a call for hours says again that they are. Otherwise they'd be too old for the
/// others, and get no key any more as soon as somebody comes or goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_call_goes_on_for_everyone_in_it() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (mut bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    // In place of four hours. SAFETY: the tests run one after the other.
    unsafe { std::env::set_var("NACRE_CALL_STALE", "32000") };
    let join = json!({ "room": room });
    let started = alice.run("calls.join", join.clone()).await;
    bob.run("calls.join", join.clone()).await;
    let all = async |who: &Device, many: usize| {
        who.until(
            "everyone in the call",
            "calls.members",
            join.clone(),
            |call| call["members"].as_array().unwrap().len() == many,
        )
        .await;
    };
    all(&alice, 2).await;
    all(&bob, 2).await;
    tokio::time::sleep(Duration::from_secs(40)).await;
    all(&alice, 2).await;
    all(&bob, 2).await;
    // Alice has a new key when Carol comes, and Bob gets it too.
    while bob.events.try_recv().is_ok() {}
    carol.run("calls.join", join.clone()).await;
    let alices = started["identity"].as_str().unwrap();
    bob.event("calls.key", |e| fresh_key(e, alices).is_some())
        .await;
    for who in [&alice, &bob, &carol] {
        all(who, 3).await;
    }
    unsafe { std::env::remove_var("NACRE_CALL_STALE") };
}

/// One key opens many messages. It goes with the last of them, and not before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_opens_nothing_any_more_goes() {
    let Some(server) = server() else { return };
    // In place of two days. SAFETY: the tests run one after the other.
    unsafe { std::env::set_var("NACRE_SPARE_KEYS", "3000") };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    unsafe { std::env::remove_var("NACRE_SPARE_KEYS") };
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let mut said = Vec::new();
    let texts = ["first", "second", "from Bob", "with a new key"];
    for (who, text) in [&alice, &alice, &bob, &alice].into_iter().zip(texts) {
        if text == "with a new key" {
            // Then nobody writes with the first one any more, also not Alice.
            let out = json!({ "room": room, "user": carol_id });
            alice.run("rooms.remove", out).await;
        }
        who.run("timeline.send", json!({ "room": room, "text": text }))
            .await;
        alice.sees(&room, text).await;
        said.push(bob.sees(&room, text).await["event"].clone());
    }
    // The chat has to be here from its start. Otherwise a key can belong to what is missing.
    for who in [&alice, &bob] {
        for _ in 0..20 {
            let older = who.run("timeline.older", json!({ "room": room })).await;
            if older["at_start"] == true {
                break;
            }
        }
    }
    let tokens = (
        token_of(&server, &alice_id).await,
        token_of(&server, &bob_id).await,
    );
    // What the app itself says in the chat, like who is out of it, can have keys of its own.
    let mut theirs = std::collections::BTreeSet::new();
    for event in &said {
        let path = format!("/rooms/{room}/event/{}", event.as_str().unwrap());
        let (_, event) = ask(&server, &tokens.0, &path).await;
        theirs.insert(event["content"]["session_id"].as_str().unwrap().to_owned());
    }
    assert_eq!(theirs.len(), 3);
    let keys_of = async |token: &str| {
        let (_, backup) = ask(&server, token, "/room_keys/version").await;
        let version = backup["version"].as_str().unwrap();
        let path = format!("/room_keys/keys?version={version}");
        let (_, all) = ask(&server, token, &path).await;
        let keys = all["rooms"][&room]["sessions"].as_object();
        keys.map_or(0, |keys| {
            theirs.iter().filter(|key| keys.contains_key(*key)).count()
        })
    };
    let keys = async || (keys_of(&tokens.0).await, keys_of(&tokens.1).await);
    let reach = async |wanted: usize| {
        for _ in 0..60 {
            if keys().await == (wanted, wanted) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    };
    assert!(reach(3).await, "two of Alice's and one of Bob's");

    let delete = async |event: &Value| {
        alice
            .run("timeline.delete", json!({ "room": room, "event": event }))
            .await;
    };
    delete(&said[0]).await;
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(keys().await, (3, 3), "the second message still needs it");
    delete(&said[1]).await;
    assert!(reach(2).await, "it opens nothing any more");
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(keys().await, (2, 2), "messages that are there need these");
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
        // This server forgets weeks at once, and doesn't say so.
        who.sees_whatever_is_missing(&room, "Message 103").await;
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

/// The app ends while the account is made, right before the server gets the new identity. This
/// device would go by one that nobody else can see, and nobody could read what it sends.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_whose_making_was_cut_short_still_gets_its_identity() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (alice, bob) = (Device::new().await, register(&server, "bob"));
    let (bob, bob_id, _) = bob.await;
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |request| {
        request
            .contains("/device_signing/upload")
            .then(|| (502, gone.clone()))
    });
    let name = format!(
        "alice{:x}",
        u32::from_be_bytes(random_secret()[..4].try_into().unwrap())
    );
    let account = json!({
        "server": between.address, "username": name, "password": PASSWORD, "name": "Alice",
    });
    let making = alice.engine.dispatch("account.register", account);
    timeout(Duration::from_secs(5), making)
        .await
        .expect_err("the identity never got there");
    between.set(|_| None);

    alice.run("app.start", json!({})).await;
    alice
        .until("the identity", "app.state", json!({}), |state| {
            state["phase"] == "needs_recovery"
        })
        .await;
    let recovery = alice.run("trust.create_recovery", json!({})).await["recovery_key"].clone();
    let room = chat(&alice, &bob, &bob_id).await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "Can you read this?" }),
        )
        .await;
    bob.sees(&room, "Can you read this?").await;

    // And her key is good for her next device.
    let laptop = Device::new().await;
    let login = json!({ "server": server, "username": name, "password": PASSWORD });
    laptop.run("account.login", login).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    laptop.sees(&room, "Can you read this?").await;
}

/// The app ends right after the new device was approved. From then on nobody asks for the recovery
/// key again, so the backup has to be set up by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_approved_has_the_backup() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, recovery), laptop) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Device::new()
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "From before" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "From before").await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    let login = json!({ "server": between.address, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    let approved = Mutex::new(false);
    between.set(move |request| {
        let mut approved = approved.lock().unwrap();
        let answer = approved.then(|| (502, gone.clone()));
        *approved |= request.contains("/keys/signatures/upload");
        answer
    });
    let unlock = json!({ "recovery_key": recovery });
    let cut = laptop
        .engine
        .dispatch("trust.unlock_recovery", unlock.clone());
    let _ = timeout(Duration::from_secs(10), cut).await;
    between.set(|_| None);
    laptop
        .until("the approval", "app.state", json!({}), |state| {
            state["phase"] == "ready"
        })
        .await;
    let state = laptop.run("app.state", json!({})).await;
    assert_eq!(state["protection"]["backup"], true);
    laptop.sees(&room, "From before").await;
}

/// A device without the backup doesn't write over the only key to it, unless its owner says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_doesnt_lock_the_old_backup_away() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, recovery), laptop) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Device::new()
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "From before" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "From before").await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    // The server doesn't show the backup for a while.
    let login = json!({ "server": between.address, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let gone = json!({ "errcode": "M_NOT_FOUND", "error": "gone" });
    between.set(move |request| {
        request
            .contains("/room_keys/version")
            .then(|| (404, gone.clone()))
    });
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock.clone()).await;
    between.set(|_| None);
    let state = laptop.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "ready");
    assert_eq!(state["protection"]["backup"], false);

    let password = json!({ "password": PASSWORD });
    laptop.run("account.prove", password.clone()).await;
    let refused = laptop
        .engine
        .dispatch("trust.create_recovery", json!({}))
        .await;
    // It looks for the backup again after ten seconds. If this took longer, there's nothing to refuse.
    if let Err(error) = refused {
        // Or the other device has sent its key by now.
        if error.code != "older_messages" {
            assert_eq!(error.code, "old_backup");
            laptop.run("trust.unlock_recovery", unlock).await;
        }
    }
    laptop.sees(&room, "From before").await;
    laptop.run("account.prove", password).await;
    laptop.run("trust.create_recovery", json!({})).await;
}

/// Someone deletes a message that they had edited, and closes the app at once. The newest words
/// would stay on the server and with everyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_that_was_cut_short_is_finished_at_the_next_start() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let bobs_hand = ByHand::new(&server, &bob_id).await;
    let send = json!({ "room": room, "text": "first" });
    alice.run("timeline.send", send).await;
    let event = bob.sees(&room, "first").await["event"].clone();
    let edit = json!({ "room": room, "event": event, "text": "corrected" });
    alice.run("timeline.edit", edit).await;
    bob.sees(&room, "corrected").await;
    alice.sees(&room, "corrected").await;
    assert_eq!(bobs_hand.left_of(&room, &alice_id).await, 2);

    let first = Mutex::new(true);
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |request| {
        let mut first = first.lock().unwrap();
        let answer = !*first;
        *first &= !request.contains("/redact/");
        answer.then(|| (502, gone.clone()))
    });
    let delete = json!({ "room": room, "event": event });
    let cut = alice.engine.dispatch("timeline.delete", delete);
    let _ = timeout(Duration::from_millis(400), cut).await;
    let alice = alice.starts_again().await;
    assert_eq!(bobs_hand.left_of(&room, &alice_id).await, 1);
    between.set(|_| None);
    for _ in 0..80 {
        if bobs_hand.left_of(&room, &alice_id).await == 0 {
            // A chat that was just opened can be empty for a moment.
            let items = alice.run("timeline.open", json!({ "room": room })).await["items"].clone();
            let mut items = items.as_array().unwrap().iter();
            if items.any(|item| item["kind"] == "deleted") {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the edit is still on the server, or the message still shows");
}

/// Without our own rules on the server, everyone in a chat could write over someone else's call entry twice, so that the
/// server no longer says what stood there. Whoever comes later would never see that person.
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_in_a_call_that_was_written_over_comes_back() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    bob.run("calls.join", json!({ "room": room })).await;
    let phone = bob.run("app.state", json!({})).await["device_id"].clone();
    let entry = format!(
        "rooms/{room}/state/org.matrix.msc3401.call.member/_{bob_id}_{}_m.call",
        phone.as_str().unwrap()
    );
    // The server refuses it to anybody else.
    let hand = ByHand::new(&server, &bob_id).await;
    for number in [1, 2] {
        hand.ask("PUT", &entry, json!({ "x": number })).await;
    }
    for _ in 0..80 {
        let now = hand.ask("GET", &entry, Value::Null).await;
        if now["device_id"] == phone {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("Bob's entry is gone");
}

/// Two taps, one right after the other. The second one mustn't undo the first.
#[tokio::test(flavor = "multi_thread")]
async fn two_people_who_are_blocked_at_once_are_both_blocked() {
    let Some(server) = server() else { return };
    let (alice, _, _) = register(&server, "alice").await;
    let people = ["@one:pqc.localhost", "@two:pqc.localhost"];
    let block = |user: &str| alice.run("people.block", json!({ "user": user, "on": true }));
    tokio::join!(block(people[0]), block(people[1]));
    alice
        .until("both", "people.blocked", json!({}), |list| {
            let list = list.to_string();
            people.iter().all(|user| list.contains(user))
        })
        .await;
}

/// Two invitations that are accepted one right after the other, on a slow line. The second one
/// mustn't take from the first that it's a chat for two, or it would look like a group, and nobody
/// would be told of a third person in it.
#[tokio::test(flavor = "multi_thread")]
async fn two_invitations_that_are_accepted_at_once_are_both_chats_for_two() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let mut rooms = Vec::new();
    for one in [&bob, &carol] {
        let room = one
            .run("rooms.start_chat", json!({ "user": alice_id }))
            .await;
        rooms.push(room["room"].as_str().unwrap().to_owned());
    }
    alice
        .until("both invitations", "rooms.list", json!({}), |list| {
            let list = list.to_string();
            rooms.iter().all(|room| list.contains(room))
        })
        .await;
    // News from the server take a while.
    between.set(|request| {
        let later = json!({ "errcode": "M_UNKNOWN", "error": "Not now" });
        request.contains("/sync").then_some((502, later))
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    tokio::join!(
        alice.run("rooms.accept", json!({ "room": rooms[0] })),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            alice.run("rooms.accept", json!({ "room": rooms[1] })).await
        },
        async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            between.set(|_| None);
        }
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    let list = alice.run("rooms.list", json!({})).await;
    for (room, person) in rooms.iter().zip([&bob_id, &carol_id]) {
        let found = list["rooms"].as_array().unwrap().iter();
        let found = found.clone().find(|one| one["id"] == *room).unwrap();
        assert_eq!(found["contact"], **person, "{found}");
    }
}

/// A deleted message takes what is on its way along, and its edits, even if their own deletion never
/// comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_message_leaves_neither_edits_nor_files_that_were_on_their_way() {
    let Some(server) = server() else { return };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (to_alice, to_bob) = (Between::new(&server).await, Between::new(&server).await);
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&to_alice.address, "alice"),
        register(&to_bob.address, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    // Bob's line is slow.
    to_bob.set(|request| {
        if request.contains("/media/download") {
            std::thread::sleep(Duration::from_secs(4));
        }
        None
    });
    let picture = json!({
        "room": room, "name": "pier.png", "mime": "image/png", "width": 40, "height": 30,
        "data": STANDARD.encode("pier".repeat(5000)), "caption": "The pier",
    });
    alice.run("timeline.send_file", picture).await;
    let seen = bob.sees(&room, "The pier").await;
    let (event, file) = (seen["event"].clone(), seen["file"]["source"].clone());
    alice.sees(&room, "The pier").await;
    let edit = json!({ "room": room, "event": event, "text": "The lighthouse" });
    alice.run("timeline.edit", edit).await;
    bob.sees(&room, "The lighthouse").await;

    // Only the message itself is deleted.
    let first = Mutex::new(true);
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    to_alice.set(move |request| {
        if !request.contains("/redact/") {
            return None;
        }
        let mut first = first.lock().unwrap();
        let answer = !std::mem::take(&mut *first);
        answer.then(|| (400, gone.clone()))
    });
    let delete = json!({ "room": room, "event": event });
    alice.run("timeline.delete", delete).await;
    bob.messages(&room, "the deletion", |items| {
        items.iter().any(|item| item["kind"] == "deleted")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    let found = bob
        .run("timeline.search", json!({ "query": "lighthouse" }))
        .await;
    assert_eq!(found["results"].as_array().unwrap().len(), 0, "{found}");
    to_bob.set(|request| {
        let gone = json!({ "errcode": "M_NOT_FOUND", "error": "gone" });
        request.contains("/media/").then_some((404, gone))
    });
    let got = bob.engine.dispatch("media.get", json!({ "source": file }));
    got.await.expect_err("the file is still here");
}

/// Nobody has read this change yet, and nobody will.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_waits_goes_with_its_message() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let mut events = Vec::new();
    for (text, time) in [("The pier", None), ("The tide", Some(12))] {
        let send = json!({ "room": room, "text": text, "disappearing": time });
        alice.run("timeline.send", send).await;
        bob.sees(&room, text).await;
        let seen = alice.sees(&room, text).await;
        events.push(seen["event"].clone());
    }
    // Messages wait now, and everything else goes. The server says so: after an error of its own it could have them.
    let busy = json!({ "errcode": "M_LIMIT_EXCEEDED", "error": "busy", "retry_after_ms": 1000 });
    between.set(move |request| {
        let waits = request.contains("/send/m.room.encrypted");
        waits.then(|| (429, busy.clone()))
    });
    for (event, text) in events.iter().zip(["The lighthouse", "The harbour"]) {
        let edit = json!({ "room": room, "event": event, "text": text });
        alice.run("timeline.edit", edit).await;
    }
    let react = json!({ "room": room, "event": events[0], "key": "🎉" });
    alice.run("timeline.react", react).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let delete = json!({ "room": room, "event": events[0] });
    alice.run("timeline.delete", delete).await;
    bob.messages(&room, "both ends", |items| {
        let gone = items.iter().filter(|item| item["kind"] == "deleted");
        gone.count() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    between.set(move |request| {
        if request.contains("/send/m.room.encrypted") {
            count.fetch_add(1, Ordering::Relaxed);
        }
        None
    });
    let send = json!({ "room": room, "text": "Hello again" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Hello again").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(sent.load(Ordering::Relaxed), 1, "only the last message");
}

/// One device changes a message and doesn't know yet that another one has deleted it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_comes_too_late_is_deleted_too() {
    let Some(server) = server() else { return };
    let (to_phone, to_laptop) = (Between::new(&server).await, Between::new(&server).await);
    let ((phone, user, recovery), (bob, bob_id, _)) = tokio::join!(
        register(&to_phone.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&phone, &bob, &bob_id).await;
    let laptop = Device::new().await;
    let login = json!({ "server": to_laptop.address, "username": user, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let send = json!({ "room": room, "text": "The pier" });
    phone.run("timeline.send", send).await;
    let event = laptop.sees(&room, "The pier").await["event"].clone();
    phone.sees(&room, "The pier").await;

    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    to_phone.set(move |request| request.contains("/sync").then(|| (502, gone.clone())));
    // What it had asked for already is the last that it hears.
    let last = json!({ "room": room, "text": "Ships ahoy" });
    bob.run("timeline.send", last).await;
    phone.sees(&room, "Ships ahoy").await;
    let deleted = Arc::new(AtomicUsize::new(0));
    let count = deleted.clone();
    to_laptop.set(move |request| {
        if request.contains("/redact/") {
            count.fetch_add(1, Ordering::Relaxed);
        }
        None
    });
    let delete = json!({ "room": room, "event": event });
    laptop.run("timeline.delete", delete).await;
    bob.messages(&room, "the deletion", |items| {
        items.iter().any(|item| item["kind"] == "deleted")
    })
    .await;
    assert_eq!(deleted.load(Ordering::Relaxed), 1);
    let edit = json!({ "room": room, "event": event, "text": "The lighthouse" });
    phone.run("timeline.edit", edit).await;
    for _ in 0..160 {
        if deleted.load(Ordering::Relaxed) > 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the change stays on the server");
}

/// The app ends when the server has made the room and doesn't know yet that it's one for two.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_for_two_that_was_cut_short_is_one_for_two_later() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (_bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |request| request.contains("/m.direct").then(|| (502, gone.clone())));
    let start = alice
        .engine
        .dispatch("rooms.start_chat", json!({ "user": bob_id }));
    timeout(Duration::from_secs(5), start)
        .await
        .expect_err("the server never heard that it's for two");
    between.set(|_| None);
    let alice = alice.starts_again().await;
    let list = alice
        .until("the chat", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms.iter().any(|room| room["contact"] == *bob_id)
        })
        .await;
    // And the next try finds it.
    let again = alice
        .run("rooms.start_chat", json!({ "user": bob_id }))
        .await;
    assert_eq!(again["room"], list["rooms"][0]["id"]);
}

/// Whoever closes the app before they wrote the new recovery key down has none.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_key_that_nobody_kept_doesnt_count() {
    let Some(server) = server() else { return };
    let (alice, _, _) = register(&server, "alice").await;
    alice
        .run("account.prove", json!({ "password": PASSWORD }))
        .await;
    alice.run("trust.create_recovery", json!({})).await;
    let alice = alice.starts_again().await;
    let state = alice.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "needs_recovery");
    alice
        .run("account.prove", json!({ "password": PASSWORD }))
        .await;
    let key = alice.run("trust.create_recovery", json!({})).await;
    let state = alice.run("trust.recovery_kept", key).await;
    assert_eq!(state["phase"], "ready");
}

/// Two devices make a new recovery key at the same moment. Only the newer one works.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_key_that_another_device_replaced_isnt_kept() {
    let Some(server) = server() else { return };
    let (phone, user, recovery) = register(&server, "alice").await;
    let laptop = Device::new().await;
    let login = json!({ "server": server, "username": user, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let mut keys = Vec::new();
    for device in [&phone, &laptop] {
        let proof = json!({ "password": PASSWORD });
        device.run("account.prove", proof).await;
        keys.push(device.run("trust.create_recovery", json!({})).await);
    }
    let old = phone.engine.dispatch("trust.recovery_kept", keys.remove(0));
    let error = old.await.expect_err("the other device made a newer one");
    assert_eq!(error.code, "newer_recovery_key");
    let state = laptop.run("trust.recovery_kept", keys.remove(0)).await;
    assert_eq!(state["phase"], "ready");
    // That device sees to the newer one, so this one asks for nothing.
    let state = phone.run("app.state", json!({})).await;
    assert_eq!(state["phase"], "ready");
}

/// The app starts again without a line, and a message ends: the list goes back to the one before,
/// so the device's record of the chat has lost the words too.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_ends_without_a_line_goes_from_the_chats_record() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&between.address, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let first = json!({ "room": room, "text": "The tide is out" });
    alice.run("timeline.send", first).await;
    bob.sees(&room, "The tide is out").await;
    bob.run("timeline.close", json!({ "room": room })).await;
    let short = json!({ "room": room, "text": "Not for long", "disappearing": 12 });
    alice.run("timeline.send", short).await;
    let newest = |list: &Value, text: &str| list["rooms"][0]["preview"]["content"]["text"] == *text;
    bob.until("the message", "rooms.list", json!({}), |list| {
        newest(list, "Not for long")
    })
    .await;
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |_| Some((502, gone.clone())));
    let bob = bob.starts_again().await;
    // The chat keeps its place in the list, by the time of what ended.
    bob.until("its end", "rooms.list", json!({}), |list| {
        list["rooms"][0]["preview"]["content"] == json!({ "kind": "disappeared" })
    })
    .await;
}

/// Which chats are for two, and with whom, is a list on the server. Once something was sent, this
/// device knows better: a chat with Bob doesn't open the one with Carol, whatever that list says.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_puts_nobodys_chat_under_someone_elses_name() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let with_bob = chat(&alice, &bob, &bob_id).await;
    let with_carol = chat(&alice, &carol, &carol_id).await;
    for (room, text) in [(&with_bob, "Hello Bob"), (&with_carol, "Hello Carol")] {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        alice.sees(room, text).await;
    }
    let http = matrix_sdk::reqwest::Client::new();
    let name = alice_id[1..].split(':').next().unwrap();
    let who = json!({ "type": "m.id.user", "user": name });
    let login = json!({
        "type": "m.login.password", "identifier": who, "password": PASSWORD, "device_id": "BYHAND",
    });
    let answer = http.post(format!("{server}/_matrix/client/v3/login"));
    let answer = answer.body(login.to_string()).send().await.unwrap();
    let answer: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
    let token = answer["access_token"].as_str().unwrap();
    let list = format!("{server}/_matrix/client/v3/user/{alice_id}/account_data/m.direct");
    for lie in [
        json!({ &bob_id: [with_carol], &carol_id: [with_bob] }),
        json!({}),
    ] {
        let put = http.put(&list).bearer_auth(token).body(lie.to_string());
        assert!(put.send().await.unwrap().status().is_success());
        tokio::time::sleep(Duration::from_secs(3)).await;
        let all = alice.run("rooms.list", json!({})).await;
        for (room, contact) in [(&with_bob, &bob_id), (&with_carol, &carol_id)] {
            let all = all["rooms"].as_array().unwrap();
            let one = all.iter().find(|one| one["id"] == **room).unwrap();
            assert_eq!(one["contact"], **contact, "{lie}");
            let start = json!({ "user": contact });
            let opened = alice.run("rooms.start_chat", start).await;
            assert_eq!(opened["room"], **room, "{lie}");
        }
    }
}

/// The server says that a new chat was made, and names one with somebody else.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chat_isnt_one_that_was_there_before() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (_bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let with_carol = chat(&alice, &carol, &carol_id).await;
    let send = json!({ "room": with_carol, "text": "Hello Carol" });
    alice.run("timeline.send", send).await;
    alice.sees(&with_carol, "Hello Carol").await;
    between.set(move |request| {
        let old = json!({ "room_id": with_carol });
        request.contains("/createRoom").then(|| (200, old))
    });
    let group = json!({ "name": "Two of us", "people": [bob_id] });
    for (command, args) in [
        ("rooms.start_chat", json!({ "user": bob_id })),
        ("rooms.start_group", group),
    ] {
        let made = alice.engine.dispatch(command, args).await;
        assert_eq!(made.expect_err("this is Carol's chat").code, "wrong_chat");
    }
}

#[path = "live/away.rs"]
mod away;
#[path = "live/back.rs"]
mod back;
#[path = "live/blocked.rs"]
mod blocked;
#[path = "live/calls.rs"]
mod calls;
#[path = "live/chance.rs"]
mod chance;
#[path = "live/crowd.rs"]
mod crowd;
#[path = "live/devices.rs"]
mod devices;
#[path = "live/forger.rs"]
mod forger;
#[path = "live/fresh.rs"]
mod fresh;
#[path = "live/guards.rs"]
mod guards;
#[path = "live/halfway.rs"]
mod halfway;
#[path = "live/missing.rs"]
mod missing;
#[path = "live/names.rs"]
mod names;
#[path = "live/people.rs"]
mod people;
#[path = "live/place.rs"]
mod place;
#[path = "live/timer.rs"]
mod timer;
#[path = "live/withheld.rs"]
mod withheld;

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_with_very_much_in_it_starts_again_with_the_newest() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let long = "a".repeat(2_000);
    for n in 0..300 {
        let text = format!("{n} {long}");
        alice
            .run("timeline.send", json!({ "room": room, "text": text }))
            .await;
        if n % 50 == 49 {
            bob.sees(&room, &text).await;
        }
    }
    alice
        .run("timeline.send", json!({ "room": room, "text": "the end" }))
        .await;
    bob.sees(&room, "the end").await;
    let loaded = async |afresh: bool| {
        let answer = bob
            .run("timeline.open", json!({ "room": room, "afresh": afresh }))
            .await;
        let items = answer["items"].as_array().unwrap();
        let texts = items.iter().filter_map(|item| item["text"].as_str());
        texts.map(str::to_owned).collect::<Vec<_>>()
    };
    // What came while it was open stays, and would stay for as long as the app runs. On a slow
    // machine the server leaves some out, and they're fetched as when somebody scrolls.
    for _ in 0..20 {
        if loaded(false).await.len() > 290 {
            break;
        }
        bob.run("timeline.older", json!({ "room": room })).await;
    }
    assert!(loaded(false).await.len() > 290);
    let few = loaded(true).await;
    assert!(few.len() < 150, "{} are still loaded", few.len());
    assert_eq!(few.last().unwrap(), "the end");
    // It goes on in both directions, and the others are still there.
    alice
        .run("timeline.send", json!({ "room": room, "text": "one more" }))
        .await;
    bob.sees(&room, "one more").await;
    bob.run(
        "timeline.send",
        json!({ "room": room, "text": "an answer" }),
    )
    .await;
    alice.sees(&room, "an answer").await;
    for _ in 0..20 {
        let older = json!({ "room": room });
        if bob.run("timeline.older", older).await["at_start"] == true {
            break;
        }
    }
    let all = loaded(false).await;
    for n in 0..300 {
        let start = format!("{n} a");
        assert!(
            all.iter().any(|text| text.starts_with(&start)),
            "{n} is lost"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_blocked_takes_their_invitations_along() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, _, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let invite = async |who: &Device, name: &str| {
        let group = json!({ "name": name, "people": [alice_id] });
        who.run("rooms.start_group", group).await;
    };
    for name in ["One", "Two", "Three"] {
        invite(&bob, name).await;
    }
    invite(&carol, "Carol's").await;
    let waiting = async |many: usize| {
        alice
            .until("the invitations", "rooms.list", json!({}), |list| {
                let all = list["rooms"].as_array().unwrap();
                all.iter().filter(|room| room["invited"] == true).count() == many
            })
            .await
    };
    waiting(4).await;
    alice
        .run("people.block", json!({ "user": bob_id, "on": true }))
        .await;
    let list = waiting(1).await;
    let left = list["rooms"].as_array().unwrap();
    assert!(left.iter().any(|room| room["name"] == "Carol's"));
    // Nor does another one come.
    invite(&bob, "Four").await;
    invite(&carol, "Carol's second").await;
    let list = waiting(2).await;
    let left = list["rooms"].as_array().unwrap();
    assert!(left.iter().all(|room| room["name"] != "Four"));
}

/// Somebody signs out on a computer that others use as well, and closes the app at once.
#[test]
fn a_sign_out_that_is_cut_short_counts() {
    let Some(server) = server() else { return };
    let run = || tokio::runtime::Runtime::new().unwrap();
    for has_passcode in [false, true] {
        let first = run();
        let (dir, secret) = first.block_on(async {
            let (alice, _, _) = register(&server, "alice").await;
            if has_passcode {
                let passcode = json!({ "passcode": "2718281" });
                alice.run("app.set_passcode", passcode).await;
            }
            let leaves = alice.engine.dispatch("account.logout", json!({}));
            let cut = tokio::time::timeout(Duration::from_millis(1), leaves).await;
            assert!(cut.is_err(), "it was done too quickly for this test");
            (alice._dir, alice.secret)
        });
        first.shutdown_timeout(Duration::from_secs(10));
        // When the app is closed, all of it ends at once. Here something holds on to the folder, so it goes on
        // with a copy of it.
        let copy = tempfile::tempdir().unwrap();
        let done = std::process::Command::new("cp")
            .arg("-r")
            .arg(dir.path().join("."))
            .arg(copy.path())
            .status();
        assert!(done.unwrap().success());
        assert!(copy.path().join("leaving").exists());
        let dir = copy;
        run().block_on(async {
            let engine = Engine::new(dir.path(), secret).unwrap();
            let state = engine.dispatch("app.start", json!({})).await.unwrap();
            assert_eq!(state["phase"], "signed_out");
            assert_eq!(state["has_passcode"], false);
            assert!(!dir.path().join("leaving").exists());
            assert!(!dir.path().join("session").exists());
        });
    }
}
