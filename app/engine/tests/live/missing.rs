//! A server that keeps a message to itself. Nobody can stop it, but it shall not go unnoticed. And
//! nothing is said about a message that is missing for an honest reason.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::sleep;

use super::{Between, Device, chat, forger::Liar, register, server};

async fn says(who: &Device, room: &str, text: &str) -> Value {
    who.run("timeline.send", json!({ "room": room, "text": text }))
        .await;
    who.sees(room, text).await["event"].clone()
}

async fn missing(who: &Device, room: &str) -> Vec<String> {
    let said = who.run("timeline.missing", json!({ "room": room })).await;
    let all = said["missing"].as_array().unwrap().iter();
    all.map(|one| one["from"].as_str().unwrap().to_owned())
        .collect()
}

/// Takes the event with this ID out of all lists in an answer.
fn take_out(answer: &mut Value, which: &dyn Fn(&Value) -> bool) {
    match answer {
        Value::Array(all) => {
            all.retain(|one| !which(one));
            all.iter_mut().for_each(|one| take_out(one, which));
        }
        Value::Object(all) => all.values_mut().for_each(|one| take_out(one, which)),
        _ => (),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_the_server_keeps_to_itself_is_missed() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    says(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    assert_eq!(missing(&bob, &room).await, [""; 0]);

    // The next message of Alice never gets to Bob, whatever he asks for.
    let kept = Arc::new(Mutex::new(None::<Value>));
    let (from, first) = (alice_id.clone(), kept.clone());
    let one = alice.sees(&room, "One").await["event"].clone();
    to_bob.tell(move |_, answer| {
        take_out(answer, &|event| {
            let is_new = event["type"] == "m.room.encrypted"
                && event["sender"] == from
                && event["event_id"].is_string()
                && event["event_id"] != one;
            let mut first = first.lock().unwrap();
            is_new && *first.get_or_insert_with(|| event["event_id"].clone()) == event["event_id"]
        });
    });
    let two = says(&alice, &room, "Two").await;
    says(&alice, &room, "Three").await;
    bob.sees_whatever_is_missing(&room, "Three").await;
    assert_eq!(kept.lock().unwrap().as_ref(), Some(&two));
    assert_eq!(missing(&bob, &room).await, [&*alice_id]);
    let items = bob.run("timeline.open", json!({ "room": room })).await;
    assert!(super::find(items["items"].as_array().unwrap(), "Two").is_none());
    // From then on everything is there again. That one stays away.
    says(&alice, &room, "Four").await;
    bob.sees_whatever_is_missing(&room, "Four").await;
    assert_eq!(missing(&bob, &room).await, [&*alice_id]);
    assert_eq!(missing(&alice, &room).await, [""; 0]);
}

/// The server keeps “Yes” for an hour, and gives it to Bob after he asked something else. In another
/// chat it says that something new was written long ago.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_the_server_held_back_says_when_it_was_written() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    says(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    let hour = 60 * 60 * 1000;
    let told = Arc::new(Mutex::new(0));
    let by = told.clone();
    let now = || {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        i64::try_from(now.unwrap().as_millis()).unwrap()
    };
    let from = now();
    to_bob.tell(move |_, answer| {
        fn change(answer: &mut Value, from: i64, by: i64) {
            match answer {
                Value::Array(all) => all.iter_mut().for_each(|one| change(one, from, by)),
                Value::Object(all) => {
                    let is_message = all
                        .get("type")
                        .is_some_and(|kind| kind == "m.room.encrypted");
                    if let Some(at) = all.get_mut("origin_server_ts")
                        && is_message
                        && at.as_i64().is_some_and(|at| at > from)
                    {
                        *at = (at.as_i64().unwrap() + by).into();
                    }
                    all.values_mut().for_each(|one| change(one, from, by));
                }
                _ => (),
            }
        }
        change(answer, from, *by.lock().unwrap());
    });
    for (text, by) in [("Yes", hour), ("No", -hour), ("Maybe", 0)] {
        *told.lock().unwrap() = by;
        let before = now();
        let event = says(&alice, &room, text).await;
        let seen = bob.sees_whatever_is_missing(&room, text).await;
        assert_eq!(seen["event"], event);
        let said = bob.run("timeline.missing", json!({ "room": room })).await;
        let late = said["late"].as_array().unwrap();
        let late = late.iter().find(|one| one["event"] == event);
        assert_eq!(late.is_some(), by != 0, "{text}: {said}");
        if let Some(late) = late {
            let written = late["written"].as_i64().unwrap();
            assert!((before - 3000..now() + 3000).contains(&written), "{said}");
        }
    }
    assert_eq!(missing(&bob, &room).await, [""; 0]);
}

/// The answer of the server gets lost, and the message goes out once more, encrypted anew. The others
/// have the first one, whose name its sender can't know.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_was_sent_twice_isnt_missed() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    says(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    let lost = Arc::new(Mutex::new(0));
    let many = lost.clone();
    // Alice's app can't see which of them the server took, either.
    line.set(|path| path.contains("/sync").then(|| (502, json!({}))));
    line.lose_answers(move |path| {
        let mut many = many.lock().unwrap();
        let is_message = path.contains("/send/m.room.encrypted/");
        *many += usize::from(is_message);
        is_message && *many <= 2
    });
    alice
        .run("timeline.send", json!({ "room": room, "text": "Two" }))
        .await;
    bob.sees(&room, "Two").await;
    alice.sees(&room, "Two").await;
    let mut tries = 0;
    while *lost.lock().unwrap() < 3 {
        tries += 1;
        assert!(tries < 300, "sent only {} times", lost.lock().unwrap());
        sleep(Duration::from_millis(100)).await;
    }
    // And still a change of it is taken for one of it, whichever the others got.
    let two = alice
        .messages(&room, "that it was sent", |items| {
            super::find(items, "Two").is_some_and(|one| one["state"] == "sent")
        })
        .await;
    let two = super::find(&two, "Two").unwrap()["event"].clone();
    let edit = json!({ "room": room, "event": two, "text": "Two, as I meant it" });
    alice.run("timeline.edit", edit).await;
    bob.sees(&room, "Two, as I meant it").await;
    line.set(|_| None);
    for text in ["Three", "Four"] {
        says(&alice, &room, text).await;
        bob.sees(&room, text).await;
    }
    assert_eq!(missing(&bob, &room).await, [""; 0]);
}

/// Bob is away while Alice deletes one message and lets another one disappear.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_was_deleted_isnt_missed() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&line.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    says(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    line.set(|_| Some((502, json!({}))));
    sleep(Duration::from_millis(500)).await;
    let two = says(&alice, &room, "Two").await;
    alice
        .run("timeline.delete", json!({ "room": room, "event": two }))
        .await;
    says(&alice, &room, "Three").await;
    alice
        .run("rooms.change", json!({ "room": room, "disappearing": 2 }))
        .await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "Four", "disappearing": 2 }),
        )
        .await;
    sleep(Duration::from_secs(4)).await;
    alice
        .run("rooms.change", json!({ "room": room, "disappearing": 0 }))
        .await;
    says(&alice, &room, "Five").await;
    line.set(|_| None);
    bob.sees(&room, "Five").await;
    assert_eq!(missing(&bob, &room).await, [""; 0]);

    // Nor what was written while she was blocked.
    let block = |on: bool| json!({ "user": alice_id, "on": on });
    bob.run("people.block", block(true)).await;
    sleep(Duration::from_secs(1)).await;
    says(&alice, &room, "Six").await;
    sleep(Duration::from_secs(1)).await;
    bob.run("people.block", block(false)).await;
    sleep(Duration::from_secs(2)).await;
    says(&alice, &room, "Seven").await;
    bob.sees(&room, "Seven").await;
    assert_eq!(missing(&bob, &room).await, [""; 0]);
}
