//! What protects the app from other people, one by one. Each of these fails when its protection is
//! taken out.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use matrix_sdk::ruma::{UserId, serde::Raw};
use matrix_sdk_base::crypto::{
    CollectStrategy,
    backups::symmetric::{ALGORITHM, SymmetricBackupKey},
};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{
    Anyone, Between, ByHand, Device, PASSWORD, chat, forger::Liar, group, register, server,
};

/// Long enough for a note from one device to another.
const ARRIVED: Duration = Duration::from_secs(3);

impl Anyone {
    /// An encrypted note to all devices of someone, as devices send them to each other.
    async fn note(&self, to: &str, kind: &str, content: Value) {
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
    let content = json!({ "key": key.to_base64().to_string() });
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
    // Someone who is in the chat, but not in the call, asks for its key.
    let ask = json!({ "room": room, "call": call });
    member
        .note(&alice_id, "io.github.orion2809.call.key.ask", ask)
        .await;
    // And someone who isn't in the chat sends one.
    let key = json!({ "room": room, "call": call, "index": 0, "key": "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=" });
    stranger
        .note(&alice_id, "io.github.orion2809.call.key", key)
        .await;
    sleep(ARRIVED).await;
    alice.run("calls.leave", json!({})).await;
    let others: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| event.event == "calls.key" && !event.data.to_string().contains(&alice_id))
        .collect();
    assert!(others.is_empty(), "{others:?}");
    let got = got.lock().unwrap();
    let keys = got.iter().filter(|kind| kind.ends_with(".call.key"));
    assert_eq!(keys.count(), 0);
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
