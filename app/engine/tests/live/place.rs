//! A server that says nothing false about who wrote what, but keeps things back or calls them by
//! other names. What people meant has to come out of what they encrypted.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use matrix_sdk::{
    room::MessagesOptions,
    ruma::{RoomId, UInt},
};
use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{
    Anyone, Between, ByHand, Device, PASSWORD, ask, chat, devices::holding, find, forger::Liar,
    group, register, server, token_of,
};

/// Whatever comes in a while.
const WHILE: Duration = Duration::from_secs(3);

/// Every object in an answer.
fn each(value: &mut Value, change: &mut impl FnMut(&mut serde_json::Map<String, Value>)) {
    match value {
        Value::Array(all) => all.iter_mut().for_each(|one| each(one, change)),
        Value::Object(all) => {
            change(all);
            all.values_mut().for_each(|one| each(one, change));
        }
        _ => (),
    }
}

/// The second message gets the name of the first.
fn swaps_names(of: String) -> impl Fn(&str, &mut Value) + Send + 'static {
    let names = Mutex::new((HashMap::<String, String>::new(), Vec::<String>::new()));
    move |_, answer| {
        let mut names = names.lock().unwrap();
        let (names, order) = &mut *names;
        each(answer, &mut |event| {
            if event.get("type") != Some(&json!("m.room.encrypted"))
                || event.get("sender") != Some(&json!(of))
            {
                return;
            }
            let Some(name) = event.get("event_id").and_then(Value::as_str) else {
                return;
            };
            let name = name.to_owned();
            if !names.contains_key(&name) {
                let new = match order.len() {
                    0 => format!("${}", "x".repeat(43)),
                    1 => order[0].clone(),
                    _ => name.clone(),
                };
                order.push(name.clone());
                names.insert(name.clone(), new);
            }
            event.insert("event_id".to_owned(), json!(names[&name]));
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_and_a_change_stay_with_the_message_they_are_for() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&liar.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    liar.tell(swaps_names(alice_id));
    let mut events = Vec::new();
    for text in ["Shall we eat at noon?", "Shall I sell the house?", "Bye"] {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        bob.sees(&room, text).await;
        events.push(alice.sees(&room, text).await["event"].clone());
    }
    let bobs = bob.sees(&room, "Shall I sell the house?").await;
    assert_eq!(bobs["event"], events[0], "the attack doesn't work");

    for event in [&events[0], &events[2]] {
        let react = json!({ "room": room, "event": event, "key": "👍" });
        alice.run("timeline.react", react).await;
    }
    for (event, text) in [(&events[0], "Yes, sell it"), (&events[2], "Bye, Bob")] {
        let edit = json!({ "room": room, "event": event, "text": text });
        alice.run("timeline.edit", edit).await;
    }
    // What the server left alone shows as it should.
    bob.messages(&room, "the third with both", |items| {
        find(items, "Bye, Bob")
            .is_some_and(|item| !item["reactions"].as_array().unwrap().is_empty())
    })
    .await;
    sleep(Duration::from_secs(1)).await;
    let bobs = bob.sees(&room, "Shall I sell the house?").await;
    assert_eq!(bobs["reactions"], json!([]), "{bobs:#}");

    // Nor does it when it comes out of the device's own store.
    let bob = bob.starts_again().await;
    let bobs = bob.sees(&room, "Shall I sell the house?").await;
    assert_eq!(bobs["reactions"], json!([]), "{bobs:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_says_what_it_belongs_to_and_when_it_ends() {
    let Some(server) = server() else { return };
    let ((alice, _, _), anyone) = tokio::join!(register(&server, "alice"), Anyone::new(&server));
    let people = json!({ "name": "Crew", "people": [anyone.user] });
    let room = alice.run("rooms.start_group", people).await["room"].clone();
    let room = room.as_str().unwrap();
    anyone.join(room).await;
    let everyone = |info: &Value| {
        let people = info["people"].as_array().unwrap();
        people.iter().filter(|p| p["invited"] == false).count() == 2
    };
    alice
        .until("both", "rooms.info", json!({ "room": room }), everyone)
        .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    for (text, time) in [("The pier", None), ("The tide", Some(600))] {
        let send = json!({ "room": room, "text": text, "disappearing": time });
        alice.run("timeline.send", send).await;
        let event = alice.sees(room, text).await["event"].clone();
        sleep(Duration::from_secs(2)).await;
        let edit = json!({ "room": room, "event": event, "text": format!("{text}, later") });
        let said = alice.run("timeline.edit", edit).await;
        assert!(said["newcomers"].is_null(), "{said}");
    }

    let id = RoomId::parse(room).unwrap();
    let mut seen = Vec::new();
    for _ in 0..80 {
        let mut options = MessagesOptions::backward();
        options.limit = UInt::from(50u32);
        let page = anyone.client.get_room(&id).unwrap().messages(options).await;
        seen = page
            .unwrap()
            .chunk
            .iter()
            .rev()
            .map(|event| event.raw().deserialize_as_unchecked::<Value>().unwrap())
            .filter(|event| event["type"] == "m.room.message")
            .collect();
        if seen.len() == 4 {
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(seen.len(), 4, "{seen:#?}");
    let place = "io.github.orion2809.place";
    let names: Vec<_> = seen.iter().map(|event| &event[place]).collect();
    assert!(names.iter().all(|name| name.is_string()), "{seen:#?}");
    assert_ne!(names[0], names[2]);
    for (message, change) in [(0, 1), (2, 3)] {
        let belongs_to = &seen[change]["content"]["io.github.orion2809.belongs_to"];
        assert_eq!(belongs_to, names[message], "{seen:#?}");
    }
    let ends = |event: &Value| {
        let content = event["content"].as_object().unwrap();
        let left = content.iter().find(|(key, _)| key.contains("expire"));
        left.and_then(|(_, seconds)| seconds.as_u64())
    };
    assert_eq!(ends(&seen[0]), None);
    assert_eq!(ends(&seen[1]), None);
    assert_eq!(ends(&seen[2]), Some(600), "{seen:#?}");
    let left = ends(&seen[3]).unwrap();
    assert!((500..600).contains(&left), "{left}");
}

/// The list of chats for two is on the server, and it may keep the list back.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_for_two_is_one_although_the_server_doesnt_say_so() {
    let Some(server) = server() else { return };
    let (to_alice, to_bob) = (Liar::new(&server).await, Liar::new(&server).await);
    for liar in [&to_alice, &to_bob] {
        liar.tell(|_, answer| {
            each(answer, &mut |object| {
                for list in ["events", "global"] {
                    if let Some(Value::Array(events)) = object.get_mut(list) {
                        events.retain(|event| event["type"] != "m.direct");
                    }
                }
            });
        });
    }
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&to_alice.address, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    // Whoever runs the server can let a third person in, in the name of one of the two.
    let hand = ByHand::new(&server, &bob_id).await;
    let invite = json!({ "user_id": carol_id });
    hand.ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    let invited = |list: &Value| !list["rooms"].as_array().unwrap().is_empty();
    carol
        .until("the invite", "rooms.list", json!({}), invited)
        .await;
    carol.run("rooms.accept", json!({ "room": room })).await;
    for one in [&alice, &bob] {
        let three = |info: &Value| info["people"].as_array().unwrap().len() == 3;
        one.until("three people", "rooms.info", json!({ "room": room }), three)
            .await;
    }
    for (one, text) in [(&alice, "Only for Bob"), (&bob, "Only for Alice")] {
        let send = json!({ "room": room, "text": text });
        let refused = one
            .engine
            .dispatch("timeline.send", send)
            .await
            .unwrap_err();
        assert_eq!(refused.code, "someone_else");
    }
    carol.run("timeline.open", json!({ "room": room })).await;
    sleep(WHILE).await;
    let carols = carol.run("timeline.open", json!({ "room": room })).await;
    let carols = carols["items"].as_array().unwrap();
    for text in ["Only for Bob", "Only for Alice"] {
        assert!(find(carols, text).is_none(), "Carol read it: {carols:#?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_words_go_although_the_server_keeps_the_news_back() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&liar.address, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "The code is 4711" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "The code is 4711").await;
    let event = alice.sees(&room, "The code is 4711").await["event"].clone();
    // Nothing new comes in from now on.
    liar.tell(|path, answer| {
        if path.contains("/sync") {
            answer["rooms"] = json!({});
        }
    });
    sleep(Duration::from_secs(1)).await;
    let delete = json!({ "room": room, "event": event });
    alice.run("timeline.delete", delete).await;
    bob.messages(&room, "the deletion", |items| {
        items.iter().any(|item| item["kind"] == "deleted")
    })
    .await;
    sleep(WHILE).await;
    let alice = alice.starts_again().await;
    let items = alice.run("timeline.open", json!({ "room": room })).await;
    assert!(!items.to_string().contains("code is 47"), "{items:#}");
}

/// The server numbers the messages. Bob gets the second of Alice's under the number of the first, and
/// she deletes the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_takes_no_other_message_with_the_same_number() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&liar.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    liar.tell(swaps_names(alice_id));
    let mut events = Vec::new();
    for text in ["Never mind", "We have a deal", "Bye"] {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        bob.sees(&room, text).await;
        events.push(alice.sees(&room, text).await["event"].clone());
    }
    let bobs = bob.sees(&room, "We have a deal").await;
    assert_eq!(bobs["event"], events[0], "the attack doesn't work");

    for event in [&events[0], &events[2]] {
        let delete = json!({ "room": room, "event": event });
        alice.run("timeline.delete", delete).await;
    }
    // What the server left alone goes as it should.
    bob.messages(&room, "without the third", |items| {
        find(items, "Bye").is_none()
    })
    .await;
    sleep(Duration::from_secs(1)).await;
    bob.sees_whatever_is_missing(&room, "We have a deal").await;
    let bob = bob.starts_again().await;
    bob.sees_whatever_is_missing(&room, "We have a deal").await;
}

/// The same while Bob can't open any of them, because the server holds the key back.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_takes_no_closed_message_with_the_same_number() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&liar.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let (held, freed, mut hold) = holding();
    *held.lock().unwrap() = Some(vec![]);
    let swap = swaps_names(alice_id);
    liar.tell(move |path, answer| {
        swap(path, answer);
        hold(answer);
    });
    let closed = |items: &[Value]| {
        let closed = items.iter().filter(|one| one["kind"] == "undecryptable");
        closed.count()
    };
    let mut events = Vec::new();
    for (before, text) in ["Never mind", "We have a deal", "Bye"].iter().enumerate() {
        let send = json!({ "room": room, "text": text });
        alice.run("timeline.send", send).await;
        bob.messages(&room, text, |items| closed(items) == before + 1)
            .await;
        events.push(alice.sees(&room, text).await["event"].clone());
    }
    for event in [&events[0], &events[2]] {
        let delete = json!({ "room": room, "event": event });
        alice.run("timeline.delete", delete).await;
    }
    // Which message it is can be read from the outside.
    bob.messages(&room, "without the third", |items| closed(items) == 2)
        .await;
    sleep(Duration::from_secs(1)).await;
    let held = held.lock().unwrap().take().unwrap();
    *freed.lock().unwrap() = held;
    bob.sees_whatever_is_missing(&room, "We have a deal").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_waited_isnt_for_who_came_meanwhile() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((mut alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "The code is 4711" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "The code is 4711").await;
    let event = alice.sees(&room, "The code is 4711").await["event"].clone();

    let gone = json!({ "errcode": "M_UNKNOWN", "error": "gone" });
    between.set(move |request| {
        let waits = request.contains("/send/m.room.encrypted");
        waits.then(|| (502, gone.clone()))
    });
    let edit = json!({ "room": room, "event": event, "text": "The code is 4712" });
    let answer = alice.run("timeline.edit", edit).await;
    assert!(answer["newcomers"].is_null(), "{answer}");
    alice
        .run("rooms.invite", json!({ "room": room, "user": carol_id }))
        .await;
    let invited = |list: &Value| !list["rooms"].as_array().unwrap().is_empty();
    carol
        .until("the invite", "rooms.list", json!({}), invited)
        .await;
    carol.run("rooms.accept", json!({ "room": room })).await;
    let three = |info: &Value| {
        let people = info["people"].as_array().unwrap();
        people.iter().filter(|p| p["invited"] == false).count() == 3
    };
    alice
        .until("three", "rooms.info", json!({ "room": room }), three)
        .await;
    between.set(|_| None);

    alice
        .event("timeline.not_changed", |data| data["room"] == *room)
        .await;
    alice.sees(&room, "The code is 4711").await;
    // The next message isn't held up by it.
    alice
        .run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    carol.sees(&room, "Hello").await;
    let items = carol.run("timeline.open", json!({ "room": room })).await;
    assert!(!items.to_string().contains("code is 47"), "{items:#}");
    // Asked again, the app says who would see it.
    let edit = json!({ "room": room, "event": event, "text": "The code is 4712" });
    let answer = alice.run("timeline.edit", edit).await;
    assert_eq!(answer["newcomers"], json!([carol_id]), "{answer}");
}

/// The server hides a device while it's being removed, and shows it again later.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_that_was_hidden_gets_nothing() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((phone, user, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&liar.address, "alice"), register(&server, "bob"));
    let laptop = Device::new().await;
    let sign_in = json!({ "server": server, "username": user, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let room = chat(&phone, &bob, &bob_id).await;
    let id = laptop.run("app.state", json!({})).await["device_id"].clone();
    let id = id.as_str().unwrap().to_owned();
    phone
        .run("timeline.send", json!({ "room": room, "text": "one" }))
        .await;
    laptop.sees(&room, "one").await;

    // All that the server needs to know about the device to show it again.
    let hand = ByHand::new(&server, &bob_id).await;
    let query = json!({ "device_keys": { &user: [] } });
    let all = hand.ask("POST", "keys/query", query).await;
    let keys = all["device_keys"][&user][&id].clone();
    assert!(keys.is_object(), "{all:#}");
    let shown = Arc::new(AtomicBool::new(false));
    let again = Arc::new(AtomicBool::new(false));
    let (now, own, name, did) = (shown.clone(), user.clone(), id.clone(), again.clone());
    liar.tell(move |path, answer| {
        if !path.contains("/keys/query") || answer["device_keys"][&own].is_null() {
            return;
        }
        let devices = answer["device_keys"][&own].as_object_mut().unwrap();
        devices.remove(&name);
        if now.load(Ordering::Relaxed) {
            devices.insert(name.clone(), keys.clone());
            did.store(true, Ordering::Relaxed);
        }
    });
    // A new device of hers makes the phone ask.
    let sign_in = json!({ "server": server, "username": user, "password": PASSWORD });
    let tablet = Device::new().await;
    tablet.run("account.login", sign_in.clone()).await;
    phone
        .until("that it's hidden", "trust.devices", json!({}), |list| {
            let all = list["devices"].as_array().unwrap();
            all.len() > 1
                && !all
                    .iter()
                    .any(|one| one["id"] == *id && one["mark"].is_string())
        })
        .await;
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    shown.store(true, Ordering::Relaxed);
    let another = Device::new().await;
    another.run("account.login", sign_in).await;
    sleep(WHILE).await;
    assert!(again.load(Ordering::Relaxed), "it was never shown again");

    liar.take(|_| true);
    phone
        .run("timeline.send", json!({ "room": room, "text": "two" }))
        .await;
    bob.sees(&room, "two").await;
    let given = liar.take(|path| path.contains("/sendToDevice/m.room.encrypted/"));
    assert!(!given.is_empty(), "no new key");
    for (_, body) in &given {
        let devices = &body["messages"][&user];
        assert!(devices[&id].is_null(), "the laptop got something");
    }
}

/// Somebody else has the recovery key, and the server doesn't let go of the backup that it opens.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_more_goes_into_a_backup_that_somebody_else_can_open() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let token = token_of(&server, &alice_id).await;
    let (_, old) = ask(&server, &token, "/room_keys/version").await;
    let old = old["version"].as_str().unwrap().to_owned();
    let count = async || {
        let path = format!("/room_keys/version/{old}");
        let (_, now) = ask(&server, &token, &path).await;
        now["count"].as_u64()
    };
    between.set(|request| {
        let refused = request.starts_with("DELETE") && request.contains("/room_keys/");
        refused.then(|| (403, json!({ "errcode": "M_FORBIDDEN", "error": "Not now" })))
    });
    // The new identity is there. That the old backup isn't gone may be said.
    let over = json!({ "password": PASSWORD });
    let _ = alice.engine.dispatch("trust.start_over", over).await;
    let before = count().await;
    // Her first message here, so it comes with a new key.
    let send = json!({ "room": room, "text": "after" });
    alice.run("timeline.send", send).await;
    let changed = bob
        .until(
            "the change",
            "trust.changed",
            json!({ "room": room }),
            |all| all["people"][0]["identity"].is_string(),
        )
        .await;
    let accept = json!({ "user": alice_id, "identity": changed["people"][0]["identity"] });
    bob.run("trust.accept_identity", accept).await;
    bob.sees(&room, "after").await;
    sleep(WHILE).await;
    assert_eq!(count().await, before, "new keys went into the old backup");

    // It doesn't stand in the way of a new one, and goes as soon as the server lets it.
    alice.run("trust.create_recovery", json!({})).await;
    between.set(|_| None);
    for _ in 0..80 {
        if count().await.is_none() {
            return;
        }
        sleep(Duration::from_millis(250)).await;
    }
    panic!("the old backup is still there");
}
