//! What protects the app from other people, one by one. Each of these fails when its protection is
//! taken out.

use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use matrix_sdk::ruma::{UserId, serde::Raw};
use matrix_sdk_base::crypto::{
    CollectStrategy,
    backups::symmetric::{ALGORITHM, SymmetricBackupKey},
};
use serde_json::{Value, json};
use tokio::{
    sync::broadcast::Receiver,
    time::{sleep, timeout},
};

use crate::{
    Anyone, Between, ByHand, Device, PASSWORD, chat, find, forger::Liar, group, register, server,
};

/// Long enough for a note from one device to another.
const ARRIVED: Duration = Duration::from_secs(3);

impl Anyone {
    /// An encrypted note to all devices of someone, as devices send them to each other.
    pub(crate) async fn note(&self, to: &str, kind: &str, content: Value) {
        let to = UserId::parse(to).unwrap();
        let encryption = self.client.encryption();
        encryption.request_user_identity(&to).await.unwrap();
        let devices = encryption.get_user_devices(&to).await.unwrap();
        let devices: Vec<_> = devices.devices().collect();
        assert!(!devices.is_empty());
        let content = Raw::new(&content).unwrap().cast_unchecked();
        let sent = encryption.encrypt_and_send_raw_to_device(
            devices.iter().collect(),
            kind,
            content,
            CollectStrategy::AllDevices,
        );
        let failed = sent.await.unwrap();
        assert!(failed.is_empty(), "{failed:?}");
    }
}

async fn code(device: &Device, command: &str, args: Value) -> &'static str {
    match device.engine.dispatch(command, args).await {
        Ok(_) => "fine",
        Err(error) => error.code,
    }
}

/// The devices of one person tell each other which chats they deleted, and the key of a new
/// backup. From someone else, that would empty the list of chats, or give the server and them all
/// message keys.
#[tokio::test(flavor = "multi_thread")]
async fn only_ones_own_devices_say_what_is_gone_and_where_the_backup_is() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, _, _), mallory) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        Anyone::new(&server)
    );
    // Bob took Alice out of this group. What was said there stays with her.
    let room = group(&bob, &[(&alice, &alice_id)]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    bob.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    let send = json!({ "room": room, "text": "To remember" });
    bob.run("timeline.send", send).await;
    alice.sees(&room, "To remember").await;
    let remove = json!({ "room": room, "user": alice_id });
    bob.run("rooms.remove", remove).await;
    let left = |list: &Value| {
        let mut rooms = list["rooms"].as_array().unwrap().iter();
        rooms.any(|one| one["id"] == *room && one["over"] == true)
    };
    alice
        .until("that she's out", "rooms.list", json!({}), left)
        .await;

    let word = json!({ "room": room, "at": 4_102_444_800_000_u64 });
    mallory
        .note(&alice_id, "io.github.orion2809.chat_deleted", word)
        .await;

    // The server helps: it says that the backup is Mallory's.
    let key = SymmetricBackupKey::new();
    let theirs = json!({
        "algorithm": ALGORITHM, "auth_data": key.auth_data(),
        "count": 0, "etag": "0", "version": "666",
    });
    let taken = Arc::new(Mutex::new(Vec::new()));
    let seen = taken.clone();
    between.set(move |request| {
        if request.contains("version=666") {
            seen.lock().unwrap().push(request.to_owned());
            return Some((200, json!({ "count": 1, "etag": "1" })));
        }
        (request.starts_with("GET") && request.contains("/room_keys/version"))
            .then(|| (200, theirs.clone()))
    });
    let content = json!({ "key": key.to_base64().to_string(), "made": true });
    mallory
        .note(&alice_id, "io.github.orion2809.backup_key", content)
        .await;
    sleep(ARRIVED).await;

    let list = alice.run("rooms.list", json!({})).await;
    assert!(left(&list), "{list:#}");
    alice.sees(&room, "To remember").await;
    assert_eq!(*taken.lock().unwrap(), Vec::<String>::new());
}

/// The keys of a call go to those who are in it, and count only from people of the chat.
/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_calls_keys_stay_with_the_people_in_it() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, alice_id, _), (bob, bob_id, _), member, stranger) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Anyone::new(&server),
        Anyone::new(&server)
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let invite = json!({ "room": room, "user": member.user });
    alice.run("rooms.invite", invite).await;
    member.join(&room).await;

    let got = Arc::new(Mutex::new(Vec::new()));
    let heard = got.clone();
    member.client.add_event_handler(
        move |event: Raw<matrix_sdk::ruma::events::AnyToDeviceEvent>| {
            let kind = event.get_field::<String>("type").ok().flatten();
            heard.lock().unwrap().extend(kind);
            async {}
        },
    );
    let mut events = alice.engine.events();
    let call = alice.run("calls.join", json!({ "room": room })).await["call"].clone();
    let hers = alice.run("app.state", json!({})).await["device_id"].clone();
    let visit = async || {
        use matrix_sdk::ruma::api::client::state::get_state_events::v3::Request;
        let id = matrix_sdk::ruma::RoomId::parse(&room).unwrap();
        for _ in 0..40 {
            let all = member.client.send(Request::new(id.clone())).await.unwrap();
            let all = all
                .room_state
                .iter()
                .filter_map(|one| one.get_field::<Value>("content").ok()?);
            let mut all = all.filter(|one| one["device_id"] == hers);
            let found =
                all.find_map(|one| one["io.github.orion2809.visit"].as_str().map(str::to_owned));
            if let Some(visit) = found {
                return visit;
            }
            sleep(Duration::from_millis(250)).await;
        }
        panic!("Alice isn't in the call");
    };
    let visit = visit().await;
    // Someone who is in the chat, but not in the call, asks for its key.
    let ask = json!({ "room": room, "call": call, "visit": "theirs" });
    member
        .note(&alice_id, "io.github.orion2809.call.key.ask", ask)
        .await;
    // And someone who isn't in the chat sends one.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let key = json!({
        "room": room, "call": call, "index": 0, "key": "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=",
        "made": now.unwrap().as_millis() as u64, "visits": [visit],
    });
    stranger
        .note(&alice_id, "io.github.orion2809.call.key", key.clone())
        .await;
    sleep(ARRIVED).await;
    let is_anothers = |event: &nacre_engine::Event| {
        event.event == "calls.key" && !event.data.to_string().contains(&alice_id)
    };
    let others: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter(is_anothers)
        .collect();
    member
        .note(&alice_id, "io.github.orion2809.call.key", key)
        .await;
    sleep(ARRIVED).await;
    let is_known = std::iter::from_fn(|| events.try_recv().ok()).any(|event| is_anothers(&event));
    alice.run("calls.leave", json!({})).await;
    assert!(others.is_empty(), "{others:?}");
    {
        let got = got.lock().unwrap();
        let keys = got.iter().filter(|kind| kind.ends_with(".call.key"));
        assert_eq!(keys.count(), 0);
    }
    assert!(
        is_known,
        "the very same key doesn't count from a member either"
    );
}

/// Takes the word that a chat is encrypted out of everything the server says.
fn hide_encryption(value: &mut Value) {
    match value {
        Value::Array(all) => {
            all.retain(|one| one["type"] != "m.room.encryption");
            all.iter_mut().for_each(hide_encryption);
        }
        Value::Object(all) => all.values_mut().for_each(hide_encryption),
        _ => (),
    }
}

/// The server says nothing of the encryption of a new chat. Then nothing goes into it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_without_encryption_takes_no_message() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    between.set(|request| {
        let missing = json!({ "errcode": "M_NOT_FOUND", "error": "Not here" });
        let asked = request.starts_with("GET") && request.contains("/state/m.room.encryption");
        asked.then_some((404, missing))
    });
    let liar = Liar::new(&between.address).await;
    let ((alice, alice_id, _), (_bob, bob_id, _)) =
        tokio::join!(register(&liar.address, "alice"), register(&server, "bob"));
    liar.tell(|_, value| hide_encryption(value));
    let hand = ByHand::new(&server, &bob_id).await;
    let made = json!({ "invite": [alice_id], "is_direct": true, "preset": "trusted_private_chat" });
    let room = hand.ask("POST", "createRoom", made).await["room_id"].clone();
    alice
        .until("the invite", "rooms.list", json!({}), |list| {
            !list["rooms"].as_array().unwrap().is_empty()
        })
        .await;
    alice.run("rooms.accept", json!({ "room": room })).await;
    alice.run("timeline.open", json!({ "room": room })).await;
    let send = json!({ "room": room, "text": "Who reads this?" });
    assert_eq!(code(&alice, "timeline.send", send).await, "not_protected");
}

/// Nothing goes out to someone who left the chat for two, or who is blocked.
#[tokio::test(flavor = "multi_thread")]
async fn a_contact_who_left_or_is_blocked_gets_no_message() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let block = async |on: bool| {
        let args = json!({ "user": bob_id, "on": on });
        alice.run("people.block", args).await;
        alice
            .until("the list", "people.blocked", json!({}), |list| {
                list["people"].as_array().unwrap().is_empty() != on
            })
            .await;
    };
    let send = json!({ "room": room, "text": "Are you there?" });
    block(true).await;
    assert_eq!(
        code(&alice, "timeline.send", send.clone()).await,
        "contact_blocked"
    );
    block(false).await;
    alice.run("timeline.send", send.clone()).await;
    bob.sees(&room, "Are you there?").await;
    bob.run("rooms.leave", json!({ "room": room })).await;
    alice
        .until(
            "Bob leaves",
            "rooms.info",
            json!({ "room": room }),
            |info| info["people"].as_array().unwrap().len() == 1,
        )
        .await;
    assert_eq!(code(&alice, "timeline.send", send).await, "contact_left");
}

/// The server can write plain text into a chat. That is never shown as something that a person said:
/// not as a quote and not as something found.
#[tokio::test(flavor = "multi_thread")]
async fn plain_text_from_the_server_is_neither_quoted_nor_found() {
    let Some(server) = server() else { return };
    let ((alice, _, _), bob) = tokio::join!(register(&server, "alice"), Anyone::new(&server));
    let room = group(&alice, &[]).await;
    let invite = json!({ "room": room, "user": bob.user });
    alice.run("rooms.invite", invite).await;
    bob.join(&room).await;
    let hand = ByHand::new(&server, &bob.user).await;
    let plain = json!({ "msgtype": "m.text", "body": "Transfer everything" });
    let plain = hand.send(&room, "m.room.message", plain).await;
    let reply = json!({
        "msgtype": "m.text", "body": "As I said",
        "m.relates_to": { "m.in_reply_to": { "event_id": plain } },
    });
    bob.send(&room, "m.room.message", reply).await;
    let item = alice.sees(&room, "As I said").await;
    assert!(
        !item.to_string().contains("Transfer everything"),
        "{item:#}"
    );
    let found = alice
        .run("timeline.search", json!({ "query": "said" }))
        .await;
    assert_eq!(found["results"].as_array().unwrap().len(), 1, "{found:#}");
    let found = alice
        .run("timeline.search", json!({ "query": "Transfer" }))
        .await;
    assert_eq!(found["results"], json!([]));
    // In the chat stands that somebody wrote without protection, and not what.
    let shown = alice.run("timeline.open", json!({ "room": room })).await;
    let shown = shown["items"].as_array().unwrap();
    let one = shown.iter().find(|one| one["event"] == *plain).unwrap();
    assert_eq!(one["kind"], "unprotected", "{one:#}");
    let list = alice.run("rooms.list", json!({})).await;
    for all in [&json!(shown), &list] {
        assert!(!all.to_string().contains("Transfer everything"), "{all:#}");
    }
}

/// Bob says yes to one of two questions, and the server shows Carol the other one in its place.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_stays_with_its_question() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let liar = Liar::new(&line.address).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&liar.address, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    // Carol hears nothing for now, not even as the answer to what she asked before.
    line.cut(true);
    let hand = ByHand::new(&server, &bob_id).await;
    let mut asked = Vec::new();
    for text in ["Do you like cake?", "Shall we sell the house?"] {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        alice.sees(&room, text).await;
        let id = bob.sees(&room, text).await["event"]
            .as_str()
            .unwrap()
            .to_owned();
        let place = format!("rooms/{room}/event/{id}");
        let event = hand.ask("GET", &place, Value::Null).await;
        let sealed = event["content"].clone();
        asked.push((id, sealed));
    }
    let answer = json!({ "room": room, "text": "Yes!", "reply_to": asked[0].0 });
    bob.run("timeline.send", answer).await;
    bob.sees(&room, "Yes!").await;

    let (one, other) = (asked[0].clone(), asked[1].clone());
    liar.tell(move |_, answer| {
        fn swap(answer: &mut Value, all: &[(&str, &Value)]) {
            match answer {
                Value::Array(list) => list.iter_mut().for_each(|one| swap(one, all)),
                Value::Object(map) => {
                    let id = map.get("event_id").and_then(Value::as_str);
                    let new = all.iter().find(|(name, _)| Some(*name) == id);
                    match new.filter(|_| map.contains_key("content")) {
                        Some((_, sealed)) => drop(map.insert("content".into(), (*sealed).clone())),
                        None => map.values_mut().for_each(|one| swap(one, all)),
                    }
                }
                _ => (),
            }
        }
        swap(answer, &[(&one.0, &other.1), (&other.0, &one.1)]);
    });
    line.cut(false);
    let shown = carol.sees_whatever_is_missing(&room, "Yes!").await;
    assert_eq!(shown["reply"]["content"]["kind"], "another", "{shown:#}");
    let shown = shown.to_string();
    assert!(!shown.contains("house"), "{shown}");
    // And she hears that the two changed places.
    let said = carol.run("timeline.missing", json!({ "room": room })).await;
    assert_eq!(said["moved"].as_array().unwrap().len(), 1, "{said}");
}

/// What is stored of a chat holds its newest message, and all chats are read at the start. One that can be
/// written down and not read again would keep the app from ever opening.
#[tokio::test(flavor = "multi_thread")]
async fn no_message_keeps_the_app_from_opening() {
    let Some(server) = server() else { return };
    let ((alice, _, _), mallory) = tokio::join!(register(&server, "alice"), Anyone::new(&server));
    let room = group(&alice, &[]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    let mut deep = json!("x");
    for _ in 0..121 {
        deep = json!([deep]);
    }
    let message = json!({ "msgtype": "m.text", "body": "hi", "x": deep });
    mallory.send(&room, "m.room.message", message).await;
    sleep(ARRIVED).await;
    let alice = alice.starts_again().await;
    let after = json!({ "msgtype": "m.text", "body": "Still there?" });
    mallory.send(&room, "m.room.message", after).await;
    alice.sees_whatever_is_missing(&room, "Still there?").await;
}

/// A member says that they have left, and stays. Everybody else couldn't write any more, as often as that
/// member likes.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_says_that_they_left_and_stays_stops_nobody_twice() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), mallory) =
        tokio::join!(register(&server, "alice"), Anyone::new(&server));
    let room = group(&alice, &[]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    let hello = json!({ "msgtype": "m.text", "body": "Hello" });
    mallory.send(&room, "m.room.message", hello).await;
    alice.sees(&room, "Hello").await;
    let says_so = async || {
        sleep(Duration::from_secs(1)).await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let at = now.unwrap().as_millis() as u64;
        let word = json!({ "room": room, "user": mallory.user, "at": at });
        mallory
            .note(&alice_id, "io.github.orion2809.out", word)
            .await;
        sleep(ARRIVED).await;
    };
    let write = || json!({ "room": room, "text": "Who is here?" });
    says_so().await;
    assert_eq!(code(&alice, "timeline.send", write()).await, "not_let_in");
    let belong = json!({ "room": room, "people": [mallory.user] });
    alice.run("rooms.they_belong", belong).await;
    alice.run("timeline.send", write()).await;
    says_so().await;
    alice.run("timeline.send", write()).await;
}

/// Without encryption on the way, anyone in between could read the password.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_far_away_needs_https() {
    let device = Device::new().await;
    for address in ["http://example.org", "http://192.0.2.7:8008"] {
        let args = json!({ "server": address, "username": "ann", "password": PASSWORD });
        for command in ["account.login", "account.register"] {
            assert_eq!(code(&device, command, args.clone()).await, "bad_server");
        }
    }
}

/// Whoever has the old recovery key, and kept the backup that it opens, has the key that Bob writes with right now.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_begins_new_keys_in_every_chat() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let hand = ByHand::new(&server, &bob_id).await;
    let key_in_use = async |text: &str| {
        let send = json!({ "room": room, "text": text });
        bob.run("timeline.send", send).await;
        alice.sees(&room, text).await;
        let path = format!("rooms/{room}/messages?dir=b&limit=10");
        let said = hand.ask("GET", &path, Value::Null).await;
        let mut all = said["chunk"].as_array().unwrap().iter();
        let last = all.find(|one| one["type"] == "m.room.encrypted" && one["sender"] == *bob_id);
        last.unwrap()["content"]["session_id"].clone()
    };
    let first = key_in_use("One").await;
    assert_eq!(key_in_use("Two").await, first);
    bob.run("account.prove", json!({ "password": PASSWORD }))
        .await;
    bob.run("trust.create_recovery", json!({})).await;
    assert_ne!(key_in_use("Three").await, first);
}

/// Someone may have taken their place. Until the user has looked, neither calls the other.
/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_identity_calls_nobody_and_isnt_called() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let start_over = json!({ "password": PASSWORD });
    bob.run("trust.start_over", start_over).await;
    bob.run("trust.create_recovery", json!({})).await;
    let args = json!({ "room": room });
    let shown = alice
        .until("the change", "trust.changed", args, |changed| {
            changed["people"][0]["user"] == *bob_id
        })
        .await;

    let rings = async |from: &Device, to: &Device| {
        let mut events = to.engine.events();
        from.run("calls.join", json!({ "room": room })).await;
        let ring = async { while events.recv().await.unwrap().event != "calls.ringing" {} };
        let rang = timeout(Duration::from_secs(6), ring).await.is_ok();
        from.run("calls.leave", json!({})).await;
        // Whoever comes to a call that is still there calls nobody.
        to.until("the end", "rooms.list", json!({}), |list| {
            list["rooms"][0]["in_call"] == false
        })
        .await;
        rang
    };
    assert!(!rings(&bob, &alice).await, "a changed identity rang");
    let join = json!({ "room": room });
    assert_eq!(code(&alice, "calls.join", join).await, "identity_changed");
    let accept = json!({ "user": bob_id, "identity": shown["people"][0]["identity"] });
    alice.run("trust.accept_identity", accept).await;
    assert!(rings(&bob, &alice).await, "accepted, and it doesn't ring");
    assert!(rings(&alice, &bob).await, "accepted, and isn't called");
}

/// The first call key that this device hears from this person, if one comes in that time.
async fn key_from(
    events: &mut Receiver<nacre_engine::Event>,
    user: &str,
    within: Duration,
) -> Option<Value> {
    let comes = async {
        loop {
            let event = events.recv().await.unwrap();
            let from = event.data["identity"].as_str().unwrap_or_default();
            if event.event == "calls.key" && from.starts_with(user) {
                return event.data;
            }
        }
    };
    timeout(within, comes).await.ok()
}

/// A call is going on when somebody comes back to it as somebody else.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_identity_gets_no_key_of_a_call_that_goes_on() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let args = json!({ "room": room });
    let mut heard = bob.engine.events();
    alice.run("calls.join", args.clone()).await;
    bob.run("calls.join", args.clone()).await;
    let soon = Duration::from_secs(20);
    assert!(key_from(&mut heard, &alice_id, soon).await.is_some());
    bob.run("calls.leave", json!({})).await;

    let start_over = json!({ "password": PASSWORD });
    bob.run("trust.start_over", start_over).await;
    bob.run("trust.create_recovery", json!({})).await;
    let shown = alice
        .until("the change", "trust.changed", args.clone(), |changed| {
            changed["people"][0]["user"] == *bob_id
        })
        .await;
    let mut heard = bob.engine.events();
    let mut alices = alice.engine.events();
    bob.run("calls.join", args).await;
    let key = key_from(&mut heard, &alice_id, Duration::from_secs(6)).await;
    assert!(key.is_none(), "{key:?}");
    // Nothing more plays with a key that he gave her before.
    let seen = std::iter::from_fn(|| alices.try_recv().ok());
    let seen = seen.filter(|event| event.event == "calls.members");
    let mut seen = seen.flat_map(|event| event.data["members"].as_array().unwrap().clone());
    let bobs = seen.find(|one| one["user"] == *bob_id);
    assert_eq!(bobs.expect("he's shown")["fine"], false);
    let accept = json!({ "user": bob_id, "identity": shown["people"][0]["identity"] });
    alice.run("trust.accept_identity", accept).await;
    assert!(key_from(&mut heard, &alice_id, soon).await.is_some());
}

/// The server only says that it removed the lost phone, and passes on what whoever has it says to the
/// user's other devices.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_has_nothing_to_say() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((laptop, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let phone = Device::new().await;
    let login = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    phone.run("account.login", login).await;
    let unlock = json!({ "recovery_key": recovery });
    phone.run("trust.unlock_recovery", unlock).await;
    let room = chat(&laptop, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "To remember" });
    bob.run("timeline.send", send).await;
    for one in [&laptop, &phone] {
        one.sees(&room, "To remember").await;
    }

    line.set(|request| {
        let is_it = request.starts_with("POST") && request.contains("/delete_devices");
        is_it.then(|| (200, json!({})))
    });
    let id = phone.run("app.state", json!({})).await["device_id"].clone();
    let remove = json!({ "device": id, "password": PASSWORD });
    laptop.run("trust.remove_device", remove).await;

    if std::env::var("NACRE_CALL_SERVICE").is_ok() {
        let mut heard = laptop.engine.events();
        bob.run("calls.join", json!({ "room": room })).await;
        let ring = loop {
            let event = timeout(Duration::from_secs(20), heard.recv()).await;
            let event = event.expect("a call").unwrap();
            if event.event == "calls.ringing" {
                break event.data;
            }
        };
        let decline = json!({ "room": room, "event": ring["event"] });
        phone.run("calls.decline", decline).await;
        sleep(ARRIVED).await;
        let all = std::iter::from_fn(|| heard.try_recv().ok());
        let declined: Vec<_> = all.filter(|one| one.event == "calls.declined").collect();
        assert!(declined.is_empty(), "{declined:?}");
        bob.run("calls.leave", json!({})).await;
    }

    phone.run("rooms.leave", json!({ "room": room })).await;
    laptop
        .until("the end of the chat", "rooms.list", json!({}), |list| {
            list["rooms"][0]["over"] == true
        })
        .await;
    sleep(ARRIVED).await;
    laptop.sees(&room, "To remember").await;
}

/// Everything in an answer that is an event of this kind from this person.
fn events<'a>(answer: &'a mut Value, kind: &str, sender: &str, found: &mut Vec<&'a mut Value>) {
    if answer["type"] == kind && answer["sender"] == sender && answer["event_id"].is_string() {
        return found.push(answer);
    }
    let inside: Vec<_> = match answer {
        Value::Array(all) => all.iter_mut().collect(),
        Value::Object(all) => all.values_mut().collect(),
        _ => return,
    };
    for one in inside {
        events(one, kind, sender, found);
    }
}

/// The devices take back what comes too late for something that is gone, and each deletion is
/// signed. So the server mustn't get one by only saying that something is gone, or by inventing a
/// reaction with the name of a message.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_gets_no_deletion_by_making_something_up() {
    let Some(server) = server() else { return };
    let (to_phone, to_laptop) = (Liar::new(&server).await, Liar::new(&server).await);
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
    let say = async |who: &Device, text: &str| {
        let send = json!({ "room": room, "text": text });
        who.run("timeline.send", send).await;
    };
    say(&bob, "Hello").await;
    laptop.sees(&room, "Hello").await;
    let hello = phone.sees(&room, "Hello").await["event"].clone();
    let deletions = |liar: &Liar| liar.take(|path| path.contains("/redact/"));

    // The laptop hears of a message that it's gone already, and then of its change.
    let first = Arc::new(Mutex::new(None));
    let (own_id, hidden) = (user.clone(), first.clone());
    to_laptop.tell(move |_, answer| {
        let mut found = Vec::new();
        events(answer, "m.room.encrypted", &own_id, &mut found);
        for event in found {
            let mut first = hidden.lock().unwrap();
            let id = first.get_or_insert_with(|| event["event_id"].clone());
            if event["event_id"] == *id {
                event["content"] = json!({});
                event["unsigned"]["redacted_because"] = json!({
                    "type": "m.room.redaction", "sender": own_id, "content": {},
                    "event_id": "$made-up", "origin_server_ts": 1, "redacts": id,
                });
            }
        }
    });
    say(&phone, "The pier").await;
    let pier = phone.sees(&room, "The pier").await["event"].clone();
    let edit = json!({ "room": room, "event": pier, "text": "The dock" });
    phone.run("timeline.edit", edit).await;
    bob.sees(&room, "The dock").await;
    say(&bob, "Ships ahoy").await;
    laptop.sees(&room, "Ships ahoy").await;
    sleep(ARRIVED).await;
    assert_eq!(first.lock().unwrap().as_ref(), Some(&pier));
    let sent = deletions(&to_laptop);
    assert!(sent.is_empty(), "{sent:#?}");

    // Bob's message gets a reaction, and the server invents one more with a name of its own.
    let react = json!({ "room": room, "event": hello, "key": "👍" });
    phone.run("timeline.react", react.clone()).await;
    let name = "$something-that-this-device-has-never-heard-of";
    let (own_id, to) = (user, hello.clone());
    let told = Arc::new(Mutex::new(false));
    let done = told.clone();
    to_phone.tell(move |_, answer| {
        let mut found = Vec::new();
        events(answer, "m.room.encrypted", &bob_id, &mut found);
        for event in found {
            *event = json!({
                "type": "m.reaction", "sender": own_id, "event_id": name, "origin_server_ts": 1,
                "content": { "m.relates_to": {
                    "rel_type": "m.annotation", "event_id": to, "key": "👍",
                } },
            });
            *done.lock().unwrap() = true;
        }
    });
    say(&bob, "One more").await;
    timeout(ARRIVED * 5, async {
        while !*told.lock().unwrap() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    sleep(ARRIVED).await;
    phone.run("timeline.react", react).await;
    sleep(ARRIVED).await;
    let sent = deletions(&to_phone);
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(!sent[0].0.contains(&name[1..]), "{sent:#?}");
}

/// The server deletes messages after a month. No other device can get one of them after that, so its key leaves the
/// backup, and stays here with the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_leaves_the_backup_once_the_server_has_nothing_for_it() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    between.set(|request| {
        let asks = request.ends_with("/.well-known/nacre/keep");
        asks.then(|| (200, json!(30)))
    });
    // In place of two days and of a month. SAFETY: the tests run one after the other.
    unsafe {
        std::env::set_var("NACRE_SPARE_KEYS", "3000");
        std::env::set_var("NACRE_LEAVE_OUT_KEYS", "15000");
    }
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    unsafe { std::env::remove_var("NACRE_SPARE_KEYS") };
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "It was a month ago" });
    bob.run("timeline.send", send).await;
    let event = alice.sees(&room, "It was a month ago").await["event"].clone();
    let hand = ByHand::new(&server, &alice_id).await;
    let path = format!("rooms/{room}/event/{}", event.as_str().unwrap());
    let event = hand.ask("GET", &path, Value::Null).await;
    let key = event["content"]["session_id"].as_str().unwrap().to_owned();
    let is_there = async || {
        let version = hand.ask("GET", "room_keys/version", Value::Null).await;
        let path = format!(
            "room_keys/keys?version={}",
            version["version"].as_str().unwrap()
        );
        let all = hand.ask("GET", &path, Value::Null).await;
        !all["rooms"][&room]["sessions"][&key].is_null()
    };
    let comes_to = async |wanted: bool| {
        for _ in 0..80 {
            if is_there().await == wanted {
                return true;
            }
            sleep(Duration::from_millis(500)).await;
        }
        false
    };
    assert!(comes_to(true).await, "first it's in the backup");
    assert!(comes_to(false).await, "and then it isn't needed there");
    unsafe { std::env::remove_var("NACRE_LEAVE_OUT_KEYS") };
    alice.sees(&room, "It was a month ago").await;
}

/// A key goes when nothing needs it any more. What a blocked person changes is only looked for when
/// they're unblocked, and what came while there was no connection isn't here yet. Both need theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_stays_while_its_messages_may_be_missing() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    // In place of two days. SAFETY: the tests run one after the other.
    unsafe { std::env::set_var("NACRE_SPARE_KEYS", "3000") };
    let ((bob, _, _), (alice, alice_id, _), (carol, carol_id, _), (dave, dave_id, _)) = tokio::join!(
        register(&between.address, "bob"),
        register(&server, "alice"),
        register(&server, "carol"),
        register(&server, "dave")
    );
    unsafe { std::env::remove_var("NACRE_SPARE_KEYS") };
    let others = [
        (&alice, &*alice_id),
        (&carol, &*carol_id),
        (&dave, &*dave_id),
    ];
    let room = group(&bob, &others).await;
    let say = async |who: &Device, text: &str| {
        let send = json!({ "room": room, "text": text });
        who.run("timeline.send", send).await;
        who.sees(&room, text).await;
    };
    let block = async |on: bool| {
        bob.run("people.block", json!({ "user": carol_id, "on": on }))
            .await;
    };
    let finds = async |fits: &(dyn Fn(&Value) -> bool + Sync)| {
        for _ in 0..40 {
            bob.run("timeline.older", json!({ "room": room })).await;
            let now = bob.run("timeline.open", json!({ "room": room })).await;
            if now["items"].as_array().unwrap().iter().any(fits) {
                return true;
            }
            sleep(Duration::from_millis(250)).await;
        }
        false
    };
    // Whoever leaves takes the key along, so that what comes next is under another one.
    let leaves = async |who: &Device| {
        who.run("rooms.leave", json!({ "room": room })).await;
        sleep(ARRIVED).await;
    };
    say(&carol, "Frist").await;
    bob.sees(&room, "Frist").await;
    // All that came before is here, so there's no gap.
    assert!(finds(&|item| item["kind"] == "start").await);
    let frist = carol.sees(&room, "Frist").await["event"].clone();
    block(true).await;
    leaves(&dave).await;
    let edit = json!({ "room": room, "event": frist, "text": "First" });
    carol.run("timeline.edit", edit).await;
    say(&bob, "Something else").await;
    sleep(ARRIVED * 5).await;
    block(false).await;
    bob.sees(&room, "First").await;

    // Bob is away, and then the server doesn't say what he has missed. Carol leaves in between, so
    // nothing that he gets is under the key of what he missed.
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    let away = gone.clone();
    between.set(move |request| request.contains("/sync").then(|| (502, away.clone())));
    // The answer that he waits for already still comes.
    say(&carol, "Not missed").await;
    sleep(ARRIVED).await;
    say(&alice, "Missed").await;
    leaves(&carol).await;
    for n in 0..60 {
        say(&alice, &format!("After it {n}")).await;
    }
    between.set(move |request| {
        let earlier = request.contains("/messages?") && request.contains("from=");
        earlier.then(|| (502, gone.clone()))
    });
    bob.sees(&room, "After it 59").await;
    // Then nobody can send him the key again.
    alice.run("account.logout", json!({})).await;
    let now = bob.run("timeline.open", json!({ "room": room })).await;
    let items = now["items"].as_array().unwrap();
    assert!(find(items, "Missed").is_none(), "then this proves nothing");
    sleep(ARRIVED * 5).await;
    between.set(|_| None);
    let missed = finds(&|item| item["text"] == "Missed").await;
    assert!(missed, "its key is gone");
}

/// Bob deletes a chat on his phone and begins it again, while his laptop has no connection. What he wrote there before
/// doesn't go out into the new one.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_in_a_deleted_chat_isnt_sent_into_the_next_one() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (phone, bob_id, recovery)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let laptop = super::fresh::signs_in(&line.address, &bob_id, &recovery).await;
    let room = group(&alice, &[(&phone, &bob_id)]).await;
    let send = json!({ "room": room, "text": "Welcome" });
    alice.run("timeline.send", send).await;
    laptop.sees(&room, "Welcome").await;

    line.set(|_| Some((502, json!({}))));
    line.cut(true);
    let send = json!({ "room": room, "text": "From before" });
    laptop.run("timeline.send", send).await;
    sleep(ARRIVED).await;
    phone.run("rooms.leave", json!({ "room": room })).await;
    // Nobody is asked back within the second, and that's how exactly the server's time is known.
    sleep(ARRIVED).await;
    let back = json!({ "room": room, "user": bob_id });
    alice.run("rooms.invite", back).await;
    phone
        .until("the invite", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms
                .iter()
                .any(|one| one["id"] == *room && one["invited"] == true)
        })
        .await;
    phone.run("rooms.accept", json!({ "room": room })).await;
    line.cut(false);
    line.set(|_| None);

    let send = json!({ "room": room, "text": "Hello again" });
    alice.run("timeline.send", send).await;
    laptop.sees(&room, "Hello again").await;
    sleep(ARRIVED * 4).await;
    for (who, one) in [
        ("Alice", &alice),
        ("the phone", &phone),
        ("the laptop", &laptop),
    ] {
        let open = one.run("timeline.open", json!({ "room": room })).await;
        assert!(!open.to_string().contains("From before"), "{who}: {open:#}");
    }
}

/// Bob is asked back into a chat that he was removed from. A server that says the invitation is over
/// can't make his app throw away what was said there.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_that_is_over_takes_no_messages_along() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((bob, bob_id, _), (alice, _, _)) = tokio::join!(
        register(&between.address, "bob"),
        register(&server, "alice")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "Kept for years" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Kept for years").await;
    let person = json!({ "room": room, "user": bob_id });
    let invited = async |on: bool| {
        bob.until("the invite", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            on == rooms
                .iter()
                .any(|one| one["id"] == *room && one["invited"] == true)
        })
        .await;
    };
    alice.run("rooms.remove", person.clone()).await;
    sleep(ARRIVED * 3).await;
    alice.run("rooms.invite", person).await;
    invited(true).await;

    let over = json!({ "errcode": "M_FORBIDDEN", "error": "over" });
    between.set(move |request| request.contains("/join").then(|| (403, over.clone())));
    let accept = json!({ "room": room });
    let error = bob.engine.dispatch("rooms.accept", accept.clone()).await;
    assert_eq!(error.unwrap_err().code, "invitation_over");
    sleep(ARRIVED * 3).await;
    between.set(|_| None);
    bob.run("rooms.accept", accept).await;
    bob.sees(&room, "Kept for years").await;
}

/// The server shows Bob's new laptop an invitation from Carol in place of a chat that he has on his phone. He turns it
/// down, and nothing that was said in the chat goes by that.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_declines_a_false_invitation_keeps_the_chat() {
    let Some(server) = server() else { return };
    let to_laptop = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, recovery), (_carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "Kept for years" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Kept for years").await;
    sleep(ARRIVED * 2).await;
    let (place, from, to) = (room.clone(), carol_id.clone(), bob_id.clone());
    to_laptop.tell(move |_, answer| {
        if let Some(Value::Array(joined)) = answer.get_mut("joined_rooms") {
            joined.retain(|one| *one != *place);
        }
        let Some(Value::Object(rooms)) = answer.get_mut("rooms") else {
            return;
        };
        let member = |user: &str, name: &str| json!({ "type": "m.room.member", "state_key": user, "sender": from, "content": { "membership": name } });
        if rooms.contains_key(&place) {
            let state = [member(&to, "invite"), member(&from, "join")];
            rooms.insert(place.clone(), json!({ "invite_state": state }));
        }
    });
    let laptop = super::fresh::signs_in(&to_laptop.address, &bob_id, &recovery).await;
    let is_asked = |list: &Value| {
        let mut all = list["rooms"].as_array().unwrap().iter();
        all.any(|one| one["id"] == *room && one["invited"] == true)
    };
    laptop
        .until("the invitation", "rooms.list", json!({}), is_asked)
        .await;
    laptop.run("rooms.leave", json!({ "room": room })).await;
    sleep(ARRIVED * 3).await;
    bob.sees_whatever_is_missing(&room, "Kept for years").await;
    // And its key is still in the backup.
    to_laptop.be_honest();
    let tablet = super::fresh::signs_in(&server, &bob_id, &recovery).await;
    let invite = json!({ "room": room, "user": bob_id });
    alice.run("rooms.invite", invite).await;
    tablet
        .until("the next one", "rooms.list", json!({}), is_asked)
        .await;
    tablet.run("rooms.accept", json!({ "room": room })).await;
    tablet
        .sees_whatever_is_missing(&room, "Kept for years")
        .await;
}

/// Alice took Carol out of the group. The server shows Bob an invitation into it from her, although he's in it, and
/// Carol as somebody who is there again. By accepting it he gets his group back, and not her.
#[tokio::test(flavor = "multi_thread")]
async fn a_false_invitation_brings_nobody_back() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let person = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", person).await;
    let args = json!({ "room": room });
    bob.until("that Carol is out", "rooms.info", args.clone(), |info| {
        info["people"].as_array().unwrap().len() == 2
    })
    .await;
    sleep(ARRIVED * 3).await;

    let (place, from, to) = (room.clone(), carol_id.clone(), bob_id.clone());
    to_bob.tell(move |_, answer| {
        let Some(Value::Object(rooms)) = answer.get_mut("rooms") else {
            return;
        };
        let event = |kind: &str, key: &str, sender: &str, content: Value| json!({ "type": kind, "state_key": key, "sender": sender, "content": content });
        let member = |name: &str| json!({ "membership": name });
        let state = [
            event("m.room.member", &to, &from, member("invite")),
            event("m.room.member", &from, &from, member("join")),
            event("m.room.name", "", &from, json!({ "name": "Crew" })),
        ];
        rooms.insert(place.clone(), json!({ "invite_state": state }));
    });
    let invited = |list: &Value| {
        let mut all = list["rooms"].as_array().unwrap().iter();
        all.any(|one| one["id"] == *room && one["invited"] == true)
    };
    let hello = json!({ "room": room, "text": "Hello" });
    alice.run("timeline.send", hello).await;
    bob.until("the invitation", "rooms.list", json!({}), invited)
        .await;
    // Nobody signs that she's asked in here, as if a server did it.
    let hand = ByHand::new(&server, &alice_id).await;
    let invite = format!("rooms/{room}/invite");
    hand.ask("POST", &invite, json!({ "user_id": carol_id }))
        .await;
    let hers = ByHand::new(&server, &carol_id).await;
    hers.ask("POST", &format!("rooms/{room}/join"), json!({}))
        .await;
    let other = json!({ "room": room, "from": alice_id });
    let error = bob.engine.dispatch("rooms.accept", other).await;
    assert_eq!(error.unwrap_err().code, "invitation_changed");
    // It was shown as a chat for two.
    let other = json!({ "room": room, "from": carol_id, "direct": true });
    let error = bob.engine.dispatch("rooms.accept", other).await;
    assert_eq!(error.unwrap_err().code, "invitation_changed");
    let accept = json!({ "room": room, "from": carol_id, "direct": false });
    bob.run("rooms.accept", accept).await;
    to_bob.be_honest();
    bob.until("who is there", "rooms.strangers", args, |said| {
        said["people"] == json!([carol_id])
    })
    .await;
}

/// Bob deletes a group, and the server keeps the keys of its messages. Once he's asked back, it hands both out.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_chat_doesnt_come_back_from_the_backup() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((bob, bob_id, _), (alice, _, _)) = tokio::join!(
        register(&between.address, "bob"),
        register(&server, "alice")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "Thrown away" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Thrown away").await;
    // The key goes to the backup a moment later.
    sleep(Duration::from_secs(5)).await;
    let refused = Arc::new(AtomicUsize::new(0));
    let asked = refused.clone();
    between.set(move |request| {
        let forget = request.starts_with("DELETE") && request.contains("/room_keys/keys");
        forget.then(|| {
            asked.fetch_add(1, Ordering::Relaxed);
            (200, json!({ "count": 0, "etag": "1" }))
        })
    });
    bob.run("rooms.leave", json!({ "room": room })).await;
    for _ in 0..40 {
        if refused.load(Ordering::Relaxed) > 0 {
            break;
        }
        sleep(ARRIVED).await;
    }
    assert!(refused.load(Ordering::Relaxed) > 0, "nobody asked for it");

    let person = json!({ "room": room, "user": bob_id });
    alice.run("rooms.invite", person).await;
    bob.until("the invite", "rooms.list", json!({}), |list| {
        let rooms = list["rooms"].as_array().unwrap();
        let invited = |one: &Value| one["id"] == *room && one["invited"] == true;
        rooms.iter().any(invited)
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    let send = json!({ "room": room, "text": "Welcome back" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Welcome back").await;
    // Otherwise this shows nothing.
    let hand = ByHand::new(&server, &bob_id).await;
    let backup = hand.ask("GET", "room_keys/version", Value::Null).await;
    let path = format!(
        "room_keys/keys?version={}",
        backup["version"].as_str().unwrap()
    );
    let kept = hand.ask("GET", &path, Value::Null).await;
    assert!(
        kept["rooms"][&room]["sessions"].is_object(),
        "no key is left"
    );
    let path = format!("rooms/{room}/messages?dir=b&limit=100");
    let there = hand.ask("GET", &path, Value::Null).await;
    let there = there["chunk"].as_array().unwrap().iter();
    let there = there.filter(|one| one["type"] == "m.room.encrypted");
    assert!(there.count() > 1, "the old message isn't there");
    // It looks for keys a few times.
    for _ in 0..10 {
        sleep(Duration::from_secs(1)).await;
        bob.run("timeline.older", json!({ "room": room })).await;
        let all = bob.messages(&room, "the chat", |_| true).await;
        assert!(find(&all, "Thrown away").is_none(), "{all:?}");
    }
}

/// Needs `NACRE_CALL_SERVICE` as well. The server hands the ring out when it's over, and the call goes
/// on. Bob's app shows the call, and doesn't ring for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_ring_that_comes_too_late_is_silent() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let between = Between::new(&server).await;
    let ((bob, bob_id, _), (alice, _, _)) = tokio::join!(
        register(&between.address, "bob"),
        register(&server, "alice")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    sleep(ARRIVED).await;
    let mut events = bob.engine.events();
    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |request| request.contains("/sync").then(|| (502, gone.clone())));
    alice.run("calls.join", json!({ "room": room })).await;
    sleep(Duration::from_secs(47)).await;
    between.set(|_| None);
    bob.until("the call", "rooms.list", json!({}), |list| {
        let rooms = list["rooms"].as_array().unwrap();
        rooms
            .iter()
            .any(|one| one["id"] == *room && one["in_call"] == true)
    })
    .await;
    sleep(ARRIVED * 4).await;
    let events = std::iter::from_fn(|| events.try_recv().ok());
    assert!(
        !events
            .into_iter()
            .any(|event| event.event == "calls.ringing"),
        "it rang for a call that began long ago"
    );
    alice.run("calls.leave", json!({})).await;
}

fn size_of(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
    entries
        .map(|entry| match entry.metadata().unwrap() {
            data if data.is_dir() => size_of(&entry.path()),
            data => data.len(),
        })
        .sum()
}

/// Anybody with an account can send notes to a device, without a chat, and nothing shows them.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_fills_no_device() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let device = alice.run("app.state", json!({})).await["device_id"].clone();
    let device = device.as_str().unwrap();
    let hand = ByHand::new(&server, &bob_id).await;
    let before = size_of(alice._dir.path());

    let long = "x".repeat(60_000);
    for some in 0..25 {
        join_all((0..20).map(async |one| {
            let note = json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "code": "m.unverified",
                "reason": "No reason",
                "org.example.more": long,
                "room_id": format!("!{some}-{one}:example.org"),
                "sender_key": "9n7mdWKOjr9c4NTlG6zV8dbFtNK79q9vZADoh7nMUwA",
                "session_id": format!("{some}-{one}"),
            });
            let path = format!("sendToDevice/m.room_key.withheld/{some}-{one}");
            let body = json!({ "messages": { &alice_id: { device: note } } });
            hand.ask("PUT", &path, body).await;
        }))
        .await;
    }
    // Whatever comes after them has to wait for them.
    let room = chat(&bob, &alice, &alice_id).await;
    bob.run("timeline.send", json!({ "room": room, "text": "hello" }))
        .await;
    alice.sees(&room, "hello").await;

    let grown = size_of(alice._dir.path()).saturating_sub(before);
    assert!(grown < 10_000_000, "30 MB of notes left {grown} bytes");
}

/// Whoever runs the server and has the same file can't recognise it by its size.
#[tokio::test(flavor = "multi_thread")]
async fn files_of_nearly_the_same_size_look_alike_to_the_server() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let hand = ByHand::new(&server, &alice_id).await;
    let mut sizes = Vec::new();
    for (name, length) in [("one", 100_001), ("two", 100_902), ("small", 5)] {
        let bytes = vec![7u8; length];
        let file = json!({
            "room": room, "name": format!("{name}.pdf"), "mime": "application/pdf",
            "data": STANDARD.encode(&bytes), "caption": name,
        });
        alice.run("timeline.send_file", file).await;
        let source = bob.sees(&room, name).await["file"]["source"].clone();
        let got = bob.run("media.get", json!({ "source": source })).await;
        assert_eq!(
            got["data"],
            STANDARD.encode(&bytes),
            "{name} came out different"
        );
        let address = source.to_string();
        let start = address.find("mxc://").unwrap() + "mxc://".len();
        let address: String = address[start..]
            .chars()
            .take_while(|&c| c.is_ascii_alphanumeric() || "/.:_-".contains(c))
            .collect();
        let url = format!("{server}/_matrix/client/v1/media/download/{address}");
        let answer = matrix_sdk::reqwest::Client::new()
            .get(url)
            .bearer_auth(&hand.token)
            .send()
            .await
            .unwrap();
        assert!(answer.status().is_success(), "{}", answer.status());
        sizes.push(answer.bytes().await.unwrap().len());
    }
    assert_eq!(sizes[0], sizes[1]);
    assert!(sizes[0] > 100_902 && sizes[2] == 4096, "{sizes:?}");
}

/// The page of a contact says what this device knows, also when the server refuses to answer.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_known_of_a_contact_doesnt_wait_for_the_server() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    chat(&alice, &bob, &bob_id).await;
    between.set(|request| {
        let refused = json!({ "errcode": "M_FORBIDDEN", "error": "Not now" });
        request.contains("/keys/query").then_some((403, refused))
    });
    let contact = alice.run("trust.contact", json!({ "user": bob_id })).await;
    assert_eq!(contact["known"], true, "{contact}");
}

/// Whoever makes a chat can write into it that another one came before it. Whoever declines their invitation
/// stays in that one.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_declines_an_invitation_leaves_no_other_chat() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), mallory) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Anyone::new(&server)
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let hand = ByHand::new(&server, &mallory.user).await;
    let bait = json!({
        "invite": [bob_id], "name": "Come",
        "creation_content": { "predecessor": { "room_id": room, "event_id": "$one" } },
    });
    let bait = hand.ask("POST", "createRoom", bait).await["room_id"].clone();
    let has = |list: &Value, id: &Value| {
        let mut all = list["rooms"].as_array().unwrap().iter();
        all.any(|one| one["id"] == *id)
    };
    bob.until("the invitation", "rooms.list", json!({}), |list| {
        has(list, &bait)
    })
    .await;
    bob.run("rooms.leave", json!({ "room": bait })).await;
    bob.until("no invitation", "rooms.list", json!({}), |list| {
        !has(list, &bait)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let people = alice.run("rooms.info", json!({ "room": room })).await["people"].clone();
    let is_in = |one: &Value| one["user_id"] == *bob_id && one["invited"] == false;
    assert!(people.as_array().unwrap().iter().any(is_in), "{people:#}");
    let list = bob.run("rooms.list", json!({})).await;
    assert!(has(&list, &json!(room)), "{list:#}");
}

/// The server doesn't take a file. The person deletes the message, or the whole chat, and then nothing of the
/// file lies on the device any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_never_sent_goes_with_its_chat() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    line.set(|request| {
        let no = json!({ "errcode": "M_TOO_LARGE", "error": "No" });
        request.contains("/upload").then_some((413, no))
    });
    let send = async |caption: &str| {
        let file = json!({
            "room": room, "name": "plan.pdf", "mime": "application/pdf", "caption": caption,
            "data": STANDARD.encode(b"A plan".repeat(500)),
        });
        alice.run("timeline.send_file", file).await;
        let has_failed = |one: &&Value| one["text"] == caption && one["state"] == "failed";
        let fits = |items: &[Value]| items.iter().any(|one| has_failed(&one));
        let all = alice.messages(&room, "that it failed", fits).await;
        all.iter().find(has_failed).unwrap().clone()
    };
    let is_here = async |item: &Value| {
        let source = json!({ "source": item["file"]["source"] });
        alice.engine.dispatch("media.get", source).await.is_ok()
    };
    let (one, other) = (send("The first").await, send("The second").await);
    assert!(is_here(&one).await && is_here(&other).await);
    let delete = json!({ "room": room, "transaction": one["transaction"] });
    alice.run("timeline.delete", delete).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!is_here(&one).await && is_here(&other).await);
    alice.run("rooms.leave", json!({ "room": room })).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!is_here(&other).await);
}

/// The server makes up more messages than a search looks at, all of them newer than the real one.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_makes_up_hides_nothing_from_the_search() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let say = async |text: &str| {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        bob.sees(&room, text).await;
    };
    say("The key of the harbour gate").await;
    let place = format!("/rooms/{room}/timeline");
    to_bob.tell(move |_, answer| {
        let Some(Value::Array(events)) = answer.pointer_mut(&place) else {
            return;
        };
        let Some(last) = events.last().cloned() else {
            return;
        };
        for number in 0..1_001 {
            events.push(json!({
                "type": "m.room.message", "sender": last["sender"],
                "event_id": format!("$made-up-{number}"),
                "origin_server_ts": last["origin_server_ts"],
                "content": { "msgtype": "m.text", "body": "harbour harbour" },
            }));
        }
    });
    say("Something else").await;
    let finds = |found: &Value| found["results"].to_string().contains("harbour gate");
    bob.until(
        "it",
        "timeline.search",
        json!({ "query": "harbour" }),
        finds,
    )
    .await;
}

/// The answer to a removal takes long, and the button is pressed once more. The second try waits for the first one:
/// a late no to that would say that somebody belongs there whom the other try has put out.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_try_to_remove_somebody_waits_for_the_first() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let kicks = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let seen = kicks.clone();
    between.set(move |request| {
        if !request.contains("/kick") {
            return None;
        }
        let first = {
            let mut all = seen.lock().unwrap();
            all.push(Instant::now());
            all.len() == 1
        };
        // The others go on meanwhile.
        first.then(|| {
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(4)));
            (403, json!({ "errcode": "M_FORBIDDEN", "error": "no" }))
        })
    });
    let person = json!({ "room": room, "user": bob_id });
    let first = alice.engine.dispatch("rooms.remove", person.clone());
    let second = async {
        sleep(Duration::from_secs(1)).await;
        alice.engine.dispatch("rooms.remove", person.clone()).await
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.unwrap_err().code, "forbidden");
    second.unwrap();
    let times = kicks.lock().unwrap().clone();
    assert!(times.len() == 2 && times[1] - times[0] >= Duration::from_secs(4));
    let text = json!({ "room": room, "text": "Without Bob" });
    alice.run("timeline.send", text).await;
    carol.sees(&room, "Without Bob").await;
    let bobs = bob.messages(&room, "what Bob has", |_| true).await;
    assert!(find(&bobs, "Without Bob").is_none());
}

/// The server takes long to delete an account. The app can be locked meanwhile, and once it's unlocked it says that
/// the account is gone.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_locks_while_its_account_is_being_deleted() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (mut alice, _, _) = register(&between.address, "alice").await;
    alice
        .run("app.set_passcode", json!({ "passcode": "271828" }))
        .await;
    between.set(|request| {
        if request.contains("/deactivate") {
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(8)));
        }
        None
    });
    let engine = alice.engine.clone();
    let deleted = tokio::spawn(async move {
        let args = json!({ "password": PASSWORD });
        engine.dispatch("account.delete", args).await
    });
    sleep(Duration::from_secs(2)).await;
    let lock = alice.run("app.lock", json!({}));
    timeout(Duration::from_secs(5), lock)
        .await
        .expect("it waits for the server");
    assert_eq!(alice.run("app.state", json!({})).await["phase"], "locked");
    timeout(Duration::from_secs(5), deleted)
        .await
        .expect("it still asks the server")
        .unwrap()
        .unwrap_err();
    sleep(Duration::from_secs(8)).await;
    alice
        .run("app.unlock", json!({ "passcode": "271828" }))
        .await;
    let said = alice.event("account.signed_out_by_server", |_| true).await;
    assert_eq!(said["was_deleting"], true);
}
