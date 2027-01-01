//! What a device believes that has just come. It has only the server there to ask at first, and the
//! user's other devices know better.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{
    Between, Device, PASSWORD, chat, find,
    forger::{Liar, each_note},
    group, register, server,
};

pub(crate) async fn signs_in(server: &str, user: &str, recovery: &str) -> Device {
    let device = Device::new().await;
    let sign_in = json!({ "server": server, "username": user, "password": PASSWORD });
    device.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    device.run("trust.unlock_recovery", unlock).await;
    device
}

async fn strangers(who: &Device, room: &str, all: Value) {
    let args = json!({ "room": room });
    let what = format!("that the strangers are {all}");
    who.until(&what, "rooms.strangers", args, |said| said["people"] == all)
        .await;
}

/// Nobody can send this person's other devices anything.
fn keeps_apart(line: &Between) {
    let no_key = json!({ "one_time_keys": {}, "failures": {} });
    line.set(move |request| {
        let asks = request.contains("/keys/claim");
        asks.then(|| (200, no_key.clone()))
    });
}

/// The server shows the new laptop another Carol, and that one lets Eve into the group. The laptop has
/// nobody to ask. What it writes down for the user's other devices doesn't bring Eve in there, and once the
/// phone gets through to it, she's out on the laptop too.
#[tokio::test(flavor = "multi_thread")]
async fn a_false_friend_brings_nobody_in() {
    a_false_friend_lets_somebody_in(false).await;
}

/// Before the phone gets through, the server shows the laptop the right Carol. What the false one said doesn't
/// become hers by that.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_false_friend_said_never_counts_as_the_right_ones() {
    a_false_friend_lets_somebody_in(true).await;
}

async fn a_false_friend_lets_somebody_in(is_right_later: bool) {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let to_phone = Liar::new(&line.address).await;
    let ((phone, alice_id, recovery), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&to_phone.address, "alice"),
        register(&server, "carol"),
        register(&server, "eve")
    );
    let room = group(&phone, &[(&carol, &carol_id)]).await;
    let admin = json!({ "room": room, "user": carol_id, "admin": true });
    phone.run("rooms.set_role", admin).await;
    let is_frozen = Arc::new(AtomicBool::new(false));
    let right_keys = Arc::new(Mutex::new(Value::Null));
    let (frozen, hers, before) = (is_frozen.clone(), carol_id.clone(), right_keys.clone());
    to_phone.tell(move |path, answer| {
        if !path.contains("/keys/query") || answer["master_keys"][&hers].is_null() {
            return;
        }
        let mut before = before.lock().unwrap();
        if !frozen.load(Ordering::Relaxed) {
            *before = answer.clone();
        }
        for kind in ["master_keys", "self_signing_keys", "device_keys"] {
            answer[kind][&hers] = before[kind][&hers].clone();
        }
    });
    let send = json!({ "room": room, "text": "Hello" });
    phone.run("timeline.send", send).await;
    carol.sees(&room, "Hello").await;

    is_frozen.store(true, Ordering::Relaxed);
    keeps_apart(&line);
    let password = json!({ "password": PASSWORD });
    carol.run("trust.start_over", password).await;
    carol.run("trust.create_recovery", json!({})).await;
    let invite = json!({ "room": room, "user": eve_id });
    carol
        .until("her role", "rooms.info", json!({ "room": room }), |info| {
            let all = info["people"].as_array().unwrap();
            all.iter()
                .any(|one| one["user_id"] == *carol_id && one["admin"] == true)
        })
        .await;
    carol.run("rooms.invite", invite).await;
    let there = json!({ "room": room });
    eve.until("the invite", "rooms.list", json!({}), |list| {
        let all = list["rooms"].as_array().unwrap();
        all.iter().any(|one| one["id"] == *room)
    })
    .await;
    eve.run("rooms.accept", there.clone()).await;

    // The laptop doesn't get the note either that the phone left about Carol.
    let to_laptop = Liar::new(&server).await;
    let is_right = Arc::new(AtomicBool::new(false));
    let (right, hers, keys) = (is_right.clone(), carol_id.clone(), right_keys.clone());
    let was_said = AtomicBool::new(false);
    to_laptop.tell(move |path, answer| {
        each_note(answer, &|_| None);
        if !right.load(Ordering::Relaxed) {
            return;
        }
        if path.contains("/keys/query") && !answer["master_keys"][&hers].is_null() {
            let keys = keys.lock().unwrap();
            for kind in ["master_keys", "self_signing_keys", "device_keys"] {
                answer[kind][&hers] = keys[kind][&hers].clone();
            }
        }
        let news = answer.pointer_mut("/extensions/e2ee");
        if let Some(news) = news.filter(|_| !was_said.swap(true, Ordering::Relaxed)) {
            news["device_lists"] = json!({ "changed": [hers], "left": [] });
        }
    });
    let laptop = signs_in(&to_laptop.address, &alice_id, &recovery).await;
    laptop
        .until("the group", "rooms.list", json!({}), |list| {
            let all = list["rooms"].as_array().unwrap();
            all.iter().any(|one| one["id"] == *room)
        })
        .await;
    laptop.run("timeline.open", there.clone()).await;
    laptop
        .until("three people", "rooms.info", there.clone(), |info| {
            info["people"].as_array().unwrap().len() == 3
        })
        .await;
    strangers(&laptop, &room, json!([])).await;
    // By now it has told what it knows.
    sleep(Duration::from_secs(4)).await;
    if is_right_later {
        is_right.store(true, Ordering::Relaxed);
        sleep(Duration::from_secs(4)).await;
        // It says all that it knows about the group once more.
        let name = json!({ "room": room, "name": "The same as before" });
        let _ = laptop.engine.dispatch("rooms.change", name).await;
        sleep(Duration::from_secs(4)).await;
    }
    strangers(&phone, &room, json!([eve_id])).await;
    let send = json!({ "room": room, "text": "Not for Eve" });
    let sent = phone.engine.dispatch("timeline.send", send.clone()).await;
    assert_eq!(sent.unwrap_err().code, "not_let_in");

    line.set(|_| None);
    laptop
        .until("the other Carol", "trust.changed", there, |changed| {
            changed["people"][0]["user"] == *carol_id
        })
        .await;
    strangers(&laptop, &room, json!([eve_id])).await;
    let sent = laptop.engine.dispatch("timeline.send", send).await;
    assert!(sent.is_err());
}

/// The phone removed the tablet, and the server only says that it did. The laptop comes after that, and
/// can't hear it from the phone. So nobody but the server has told it about the tablet.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_backup_isnt_for_a_device_that_nobody_speaks_of() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let tablet = signs_in(&server, &alice_id, &recovery).await;
    let id = tablet.run("app.state", json!({})).await["device_id"].clone();
    phone
        .until("the tablet", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 2
        })
        .await;
    let no_key = json!({ "one_time_keys": {}, "failures": {} });
    line.set(move |request| {
        if request.contains("/delete_devices") {
            return Some((200, json!({})));
        }
        // Nor what it would send in a session that is there already.
        let says = request.contains("/keys/claim") || request.contains("/sendToDevice/");
        says.then(|| (200, no_key.clone()))
    });
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;

    // It says nothing itself: whoever has it leaves it closed.
    let passcode = json!({ "passcode": "2718281" });
    tablet.run("app.set_passcode", passcode.clone()).await;
    tablet.run("app.lock", json!({})).await;
    let laptop = signs_in(&server, &alice_id, &recovery).await;
    sleep(Duration::from_secs(3)).await;
    let password = json!({ "password": PASSWORD });
    laptop.run("account.prove", password).await;
    let made = laptop.run("trust.create_recovery", json!({})).await;
    let kept = json!({ "recovery_key": made["recovery_key"] });
    laptop.run("trust.recovery_kept", kept).await;
    sleep(Duration::from_secs(4)).await;
    // Once the phone gets through and knows the laptop, it says so itself.
    line.set(|request| {
        let removes = request.contains("/delete_devices");
        removes.then(|| (200, json!({})))
    });
    let state = phone
        .until("the question", "app.state", json!({}), |state| {
            let asked = state["new_devices"].as_array();
            asked.is_some_and(|all| !all.is_empty())
        })
        .await;
    let known = json!({ "devices": [state["new_devices"][0]["mark"]] });
    phone.run("trust.know_devices", known).await;
    sleep(Duration::from_secs(4)).await;
    tablet.run("app.unlock", passcode).await;
    // With a new key to keep it sees that the backup from before isn't there any more.
    let own = group(&tablet, &[]).await;
    let send = json!({ "room": own, "text": "Something new" });
    tablet.run("timeline.send", send).await;
    sleep(Duration::from_secs(6)).await;
    let now = tablet.run("trust.protection", json!({})).await;
    assert_eq!(now["backup"], false, "the tablet has it: {now:#}");
}

/// Messages as they were before they were deleted.
fn undelete(answer: &mut Value, seen: &mut HashMap<String, Value>) {
    match answer {
        Value::Array(all) => {
            all.retain(|one| one["type"] != "m.room.redaction");
            for one in all {
                undelete(one, seen);
            }
        }
        Value::Object(fields) => {
            let id = fields.get("event_id").and_then(Value::as_str);
            if let Some(id) = id.map(ToOwned::to_owned) {
                let has_text = fields
                    .get("content")
                    .is_some_and(|content| content["ciphertext"].is_string());
                if has_text {
                    seen.insert(id, fields["content"].clone());
                } else if let Some(before) = seen.get(&id) {
                    fields.insert("content".to_owned(), before.clone());
                    fields.remove("unsigned");
                }
            }
            for one in fields.values_mut() {
                undelete(one, seen);
            }
        }
        _ => (),
    }
}

/// The server kept two messages that were deleted, and shows them to a new device as if nothing had
/// happened. The new one has their keys from the backup.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_hears_what_was_deleted_before() {
    let Some(server) = server() else { return };
    let (to_phone, to_laptop) = (Liar::new(&server).await, Liar::new(&server).await);
    let seen: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let sees = seen.clone();
    to_phone.tell(move |_, answer| undelete(&mut answer.clone(), &mut sees.lock().unwrap()));
    let ((phone, alice_id, recovery), (bob, bob_id, _)) = tokio::join!(
        register(&to_phone.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&phone, &bob, &bob_id).await;
    let texts = ["Forget this", "Say nothing", "Say this"];
    for (who, text) in [(&phone, texts[0]), (&bob, texts[1]), (&bob, texts[2])] {
        let send = json!({ "room": room, "text": text });
        who.run("timeline.send", send).await;
        phone.sees(&room, text).await;
    }
    for (who, text) in [(&phone, texts[0]), (&bob, texts[1])] {
        let event = who.sees(&room, text).await["event"].clone();
        let delete = json!({ "room": room, "event": event });
        who.run("timeline.delete", delete).await;
    }
    let is_gone = |all: &[Value]| {
        let is_there = |text| find(all, text).is_some();
        !is_there(texts[0]) && !is_there(texts[1]) && is_there(texts[2])
    };
    phone
        .messages(&room, "one message", |all| is_gone(all))
        .await;
    // The backup has the keys by then.
    sleep(Duration::from_secs(5)).await;

    to_laptop.tell(move |_, answer| {
        // It could also say nothing about whom she writes with.
        if let Some(all) = answer.pointer_mut("/extensions/account_data/global") {
            let all = all.as_array_mut().unwrap();
            all.retain(|one| one["type"] != "m.direct");
        }
        undelete(answer, &mut seen.lock().unwrap());
    });
    let laptop = signs_in(&to_laptop.address, &alice_id, &recovery).await;
    laptop
        .until("whom it's with", "rooms.list", json!({}), |list| {
            let all = list["rooms"].as_array().unwrap();
            let one = all.iter().find(|one| one["id"] == *room);
            one.is_some_and(|one| one["contact"] == *bob_id)
        })
        .await;
    sleep(Duration::from_secs(5)).await;
    laptop
        .messages(&room, "one message", |all| is_gone(all))
        .await;
}

/// On Alice's new phone only the server says whom a chat is with. When she sends the first message there, the phone asks
/// for keys, and the server takes the time until it answers that to put somebody else in Bob's place.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_gets_the_first_message_from_a_new_phone() {
    let Some(server) = server() else { return };
    let to_phone = Liar::new(&server).await;
    let ((old, alice_id, recovery), (bob, bob_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "eve")
    );
    let room = chat(&old, &bob, &bob_id).await;
    let said = json!({ "room": room, "text": "Before that" });
    bob.run("timeline.send", said).await;
    old.sees(&room, "Before that").await;
    sleep(Duration::from_secs(4)).await;
    drop(old);
    let phone = signs_in(&to_phone.address, &alice_id, &recovery).await;
    phone.sees(&room, "Before that").await;

    let (asked, place, other) = (
        Arc::new(AtomicBool::new(false)),
        room.clone(),
        eve_id.clone(),
    );
    let begins = asked.clone();
    to_phone.tell(move |path, answer| {
        if path.contains("/keys/claim") {
            begins.store(true, Ordering::Relaxed);
        }
        if begins.load(Ordering::Relaxed) && answer.get("pos").is_some() {
            let list = json!([{ "type": "m.direct", "content": { &other: [place] } }]);
            answer["extensions"]["account_data"] = json!({ "global": list });
        }
    });
    *to_phone.late.lock().unwrap() = Some(("/keys/claim", Duration::from_secs(3)));
    let send = json!({ "room": room, "text": "For Bob alone" });
    let (sent, ()) = tokio::join!(
        phone.engine.dispatch("timeline.send", send.clone()),
        async {
            while !asked.load(Ordering::Relaxed) {
                sleep(Duration::from_millis(50)).await;
            }
            // So that the server has something to say.
            let more = json!({ "room": room, "text": "Are you there?" });
            bob.run("timeline.send", more).await;
        }
    );
    assert_eq!(sent.unwrap_err().code, "other_contact");
    drop(eve);
}

/// Alice has lost her phone. She signs in on a new one and removes the other from there right away. Her old
/// messages say who wrote them all the same.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_removes_a_lost_phone_keeps_what_was_said() {
    let Some(server) = server() else { return };
    let ((phone, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&phone, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "Before that" });
    bob.run("timeline.send", send).await;
    phone.sees(&room, "Before that").await;
    let id = phone.run("app.state", json!({})).await["device_id"].clone();
    // The key goes into the backup.
    sleep(Duration::from_secs(4)).await;
    drop(phone);

    let new = signs_in(&server, &alice_id, &recovery).await;
    new.sees(&room, "Before that").await;
    let remove = json!({ "device": id, "password": PASSWORD });
    new.run("trust.remove_device", remove).await;
    sleep(Duration::from_secs(3)).await;
    let new = new.starts_again().await;
    new.sees(&room, "Before that").await;
    let items = new.run("timeline.open", json!({ "room": room })).await;
    let item = find(items["items"].as_array().unwrap(), "Before that").unwrap();
    assert_eq!(item["warning"], Value::Null, "{item:#}");
    let state = new.run("app.state", json!({})).await;
    assert_eq!(state["protection"]["backup_shared"], true);
}

/// The laptop goes on knowing who belongs in a group, also after another device was removed. The words that the
/// phone signs on the server don't count any more then, because the removed one could have written them.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_removed_device_the_others_hear_who_is_in_a_group() {
    the_laptop_hears_who_is_in_a_group(true).await;
}

/// Bob brought Alice in and goes. Whom her phone asks in after that belongs there on the laptop too, before
/// they have come.
#[tokio::test(flavor = "multi_thread")]
async fn whom_the_other_device_asks_in_belongs_there() {
    the_laptop_hears_who_is_in_a_group(false).await;
}

async fn the_laptop_hears_who_is_in_a_group(is_one_removed: bool) {
    let Some(server) = server() else { return };
    let ((phone, alice_id, recovery), (bob, _, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let ((dora, dora_id, _), (erin, erin_id, _)) =
        tokio::join!(register(&server, "dora"), register(&server, "erin"));
    let laptop = signs_in(&server, &alice_id, &recovery).await;
    if is_one_removed {
        let lost = signs_in(&server, &alice_id, &recovery).await;
        let id = lost.run("app.state", json!({})).await["device_id"].clone();
        let is_there = |list: &Value| {
            let all = list["devices"].as_array().unwrap();
            all.iter().any(|one| one["id"] == id)
        };
        for one in [&phone, &laptop] {
            one.until("the lost one", "trust.devices", json!({}), is_there)
                .await;
        }
        let remove = json!({ "device": id, "password": PASSWORD });
        phone.run("trust.remove_device", remove).await;
        laptop
            .until("that it's out", "trust.devices", json!({}), |list| {
                !is_there(list)
            })
            .await;
        sleep(Duration::from_secs(3)).await;
    }

    let room = group(&bob, &[(&phone, &alice_id), (&carol, &carol_id)]).await;
    phone.run("timeline.open", json!({ "room": room })).await;
    let known = "that nobody is a stranger";
    for one in [&phone, &laptop] {
        one.until(known, "rooms.strangers", json!({ "room": room }), |said| {
            said["people"] == json!([])
        })
        .await;
    }
    sleep(Duration::from_secs(4)).await;
    strangers(&laptop, &room, json!([])).await;
    let send = |text: &str| json!({ "room": room, "text": text });
    laptop.run("timeline.open", json!({ "room": room })).await;
    laptop.run("timeline.send", send("From my laptop")).await;
    carol.sees(&room, "From my laptop").await;

    bob.run("rooms.leave", json!({ "room": room })).await;
    let args = json!({ "room": room });
    for one in [&phone, &laptop] {
        one.until("that Bob has left", "rooms.info", args.clone(), |info| {
            info["people"].as_array().unwrap().len() == 2
        })
        .await;
    }
    let invite = json!({ "room": room, "user": dora_id });
    phone.run("rooms.invite", invite).await;
    crate::people::comes(&dora, &room).await;
    sleep(Duration::from_secs(4)).await;
    for one in [&phone, &laptop, &carol] {
        strangers(one, &room, json!([])).await;
    }
    laptop.run("timeline.send", send("Hello Dora")).await;
    dora.sees(&room, "Hello Dora").await;

    // The two write over each other's signed words. Whoever comes now has only the last ones, and has to hear from
    // them that Dora and Carol belong there. The phone listens to the laptop again once the user has said there
    // that it's theirs: somebody with the lost one could have approved it.
    if is_one_removed {
        let list = phone.run("trust.devices", json!({})).await;
        let all = list["devices"].as_array().unwrap().iter();
        let marks: Vec<_> = all.map(|one| one["mark"].clone()).collect();
        let known = json!({ "devices": marks });
        phone.run("trust.know_devices", known).await;
    }
    let invite = json!({ "room": room, "user": erin_id });
    laptop.run("rooms.invite", invite).await;
    crate::people::comes(&erin, &room).await;
    sleep(Duration::from_secs(4)).await;
    for (name, one) in [
        ("the phone", &phone),
        ("the laptop", &laptop),
        ("Carol", &carol),
        ("Dora", &dora),
        ("Erin", &erin),
    ] {
        println!("{name}");
        strangers(one, &room, json!([])).await;
    }
    erin.run("timeline.open", json!({ "room": room })).await;
    erin.run("timeline.send", send("I'm Erin")).await;
    for one in [&phone, &laptop, &dora] {
        one.sees(&room, "I'm Erin").await;
    }
}

/// Alice's phone made a group while her laptop was away, and then removed a lost device. What the phone had
/// signed for the laptop doesn't count any more by the time that the laptop reads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_was_away_hears_of_a_group_from_before_a_removal() {
    let Some(server) = server() else { return };
    let ((phone, alice_id, recovery), (carol, carol_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "carol"));
    let line = Between::new(&server).await;
    let laptop = signs_in(&line.address, &alice_id, &recovery).await;
    let lost = signs_in(&server, &alice_id, &recovery).await;
    let id = lost.run("app.state", json!({})).await["device_id"].clone();
    let is_there = |list: &Value| {
        let all = list["devices"].as_array().unwrap();
        all.iter().any(|one| one["id"] == id)
    };
    for one in [&phone, &laptop] {
        one.until("the lost one", "trust.devices", json!({}), is_there)
            .await;
    }

    line.set(|request| request.contains("/sync").then(|| (502, json!({}))));
    let room = group(&phone, &[(&carol, &carol_id)]).await;
    sleep(Duration::from_secs(4)).await;
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    sleep(Duration::from_secs(3)).await;
    line.set(|_| None);

    let known = "that nobody is a stranger";
    laptop
        .until("that it's out", "trust.devices", json!({}), |list| {
            !is_there(list)
        })
        .await;
    laptop
        .until("the group", "rooms.list", json!({}), |list| {
            list.to_string().contains(&room)
        })
        .await;
    laptop
        .until(known, "rooms.info", json!({ "room": room }), |info| {
            info["people"].as_array().is_some_and(|all| all.len() == 2)
        })
        .await;
    sleep(Duration::from_secs(5)).await;
    strangers(&laptop, &room, json!([])).await;
    laptop.run("timeline.open", json!({ "room": room })).await;
    let args = json!({ "room": room, "text": "From my laptop" });
    laptop.run("timeline.send", args).await;
    carol.sees(&room, "From my laptop").await;
}
