//! A server that passes on what it likes, when and under which number it likes. It can't read any of
//! it, and what the people see shall still not be its choice, or say so.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::sleep;

use super::{Between, Device, chat, find, forger::Liar, group, register, server};

/// What the server does with one event.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    PassOn,
    /// Until it's set to something else. Then it comes behind whatever is new.
    Hold,
    /// Something empty that the chat doesn't show comes in its place.
    Empty,
    /// It gets this ID, which another one has.
    Under(String),
    /// Sent this long ago, in milliseconds.
    Older(i64),
    /// Its sender deleted it, says the server, before it has come.
    DeletedAhead,
}

#[derive(Default)]
struct Plan {
    /// What happens with the next new event.
    next: Option<Way>,
    ways: BTreeMap<String, Way>,
    held: BTreeMap<String, Value>,
    /// To be put behind the next new event.
    to_come: Vec<Value>,
}

/// Does with the messages of one person what it's told to.
#[derive(Clone)]
struct Picks(Arc<Mutex<Plan>>);

impl Picks {
    fn at(to_bob: &Liar, sender: &str) -> Self {
        let plan = Arc::new(Mutex::new(Plan::default()));
        let (all, sender) = (plan.clone(), sender.to_owned());
        to_bob.tell(move |_, answer| Self::change(&mut all.lock().unwrap(), &sender, answer));
        Self(plan)
    }

    fn next(&self, way: Way) {
        self.0.lock().unwrap().next = Some(way);
    }

    /// The ID of the event that this happened to.
    async fn which(&self, way: &Way) -> String {
        for _ in 0..300 {
            let plan = self.0.lock().unwrap();
            if plan.next.is_none()
                && let Some((id, _)) = plan.ways.iter().rfind(|(_, one)| *one == way)
            {
                return id.clone();
            }
            drop(plan);
            sleep(Duration::from_millis(100)).await;
        }
        panic!("Nothing came for {way:?}");
    }

    /// What was held back comes with the next new event, behind it.
    fn let_go(&self, id: &str) {
        let mut plan = self.0.lock().unwrap();
        plan.ways.insert(id.to_owned(), Way::PassOn);
        let event = plan.held.remove(id).unwrap();
        plan.to_come.push(event);
    }

    fn change(plan: &mut Plan, sender: &str, answer: &mut Value) {
        match answer {
            Value::Array(all) => {
                let mut kept = Vec::new();
                for mut one in std::mem::take(all) {
                    let is_new = Self::change_one(plan, sender, &mut one);
                    let Some(is_new) = is_new else { continue };
                    kept.push(one);
                    if is_new {
                        kept.append(&mut plan.to_come);
                    }
                }
                *all = kept;
            }
            Value::Object(all) => {
                for one in all.values_mut() {
                    Self::change(plan, sender, one);
                }
            }
            _ => (),
        }
    }

    /// Whether it's new. Nothing if it goes.
    fn change_one(plan: &mut Plan, sender: &str, one: &mut Value) -> Option<bool> {
        let is_message = one["type"] == "m.room.encrypted" && one["sender"] == sender;
        let Some(id) = one["event_id"].as_str().filter(|_| is_message) else {
            Self::change(plan, sender, one);
            return Some(false);
        };
        let id = id.to_owned();
        let is_new = !plan.ways.contains_key(&id);
        if is_new {
            let way = plan.next.take().unwrap_or(Way::PassOn);
            plan.ways.insert(id.clone(), way);
        }
        match &plan.ways[&id] {
            Way::PassOn => (),
            Way::Hold => {
                plan.held.insert(id, one.take());
                return None;
            }
            Way::Empty => {
                one["type"] = "x.y".into();
                one["content"] = json!({});
            }
            Way::Under(other) => one["event_id"] = other.as_str().into(),
            Way::Older(by) => {
                one["origin_server_ts"] = (one["origin_server_ts"].as_i64().unwrap() - by).into();
            }
            Way::DeletedAhead => {
                let content = json!({ "redacts": id });
                let deletion = json!({
                    "type": "m.room.redaction", "event_id": "$ahead", "sender": sender,
                    "origin_server_ts": one["origin_server_ts"], "redacts": id, "content": content,
                });
                plan.held.insert(id, std::mem::replace(one, deletion));
            }
        }
        Some(is_new)
    }
}

async fn send(who: &Device, room: &str, text: &str) {
    who.run("timeline.send", json!({ "room": room, "text": text }))
        .await;
    who.sees(room, text).await;
}

async fn edit(who: &Device, room: &str, text: &str, new: &str) {
    let event = who.sees(room, text).await["event"].clone();
    let edit = json!({ "room": room, "event": event, "text": new });
    who.run("timeline.edit", edit).await;
    who.messages(room, "that it was sent", |items| {
        find(items, new).is_some_and(|one| one["state"] == "sent")
    })
    .await;
}

/// Alice changes the hour twice. The server gives Bob the second change first, and the first one when
/// she has written something else.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_word_is_the_one_that_was_written_last() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    send(&alice, &room, "At five").await;
    bob.sees(&room, "At five").await;

    let picks = Picks::at(&to_bob, &alice_id);
    picks.next(Way::Hold);
    edit(&alice, &room, "At five", "At six").await;
    let first = picks.which(&Way::Hold).await;
    edit(&alice, &room, "At six", "At seven").await;
    bob.sees_whatever_is_missing(&room, "At seven").await;

    picks.let_go(&first);
    send(&alice, &room, "See you").await;
    bob.sees_whatever_is_missing(&room, "See you").await;
    sleep(Duration::from_secs(1)).await;
    let bob = bob.starts_again().await;
    let items = bob.run("timeline.open", json!({ "room": room })).await;
    let items = items["items"].as_array().unwrap();
    assert!(find(items, "At seven").is_some(), "{items:?}");
    // And the one that came late is said to stand in the wrong place.
    let said = bob.run("timeline.missing", json!({ "room": room })).await;
    assert_eq!(said["missing"], json!([]), "{said}");
    assert_eq!(said["moved"], json!([first]), "{said}");
}

/// The server keeps messages of Alice to itself, and does something so that nobody misses them.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_the_server_does_hides_that_a_message_is_missing() {
    let Some(server) = server() else { return };
    let (to_bob, line) = (Liar::new(&server).await, Between::new(&server).await);
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&to_bob.address, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    send(&alice, &room, "One").await;
    let one = bob.sees(&room, "One").await["event"].clone();
    let one = one.as_str().unwrap().to_owned();
    let picks = Picks::at(&to_bob, &alice_id);
    let missing = async || {
        let said = bob.run("timeline.missing", json!({ "room": room })).await;
        let all = said["missing"].as_array().unwrap().clone();
        assert!(all.iter().all(|one| one["from"] == *alice_id), "{said}");
        all.len()
    };

    let ways = [Way::Empty, Way::Under(one), Way::Hold];
    for (nth, way) in ways.iter().enumerate() {
        if *way == Way::Hold {
            // It takes the message, says that it couldn't, and gets it a second time.
            let lost = Mutex::new(false);
            line.lose_answers(move |path| {
                let mut lost = lost.lock().unwrap();
                let is_message = path.contains("/send/m.room.encrypted/");
                is_message && !std::mem::replace(&mut *lost, true)
            });
        }
        picks.next(way.clone());
        send(&alice, &room, &format!("Kept {nth}")).await;
        picks.which(way).await;
        let then = format!("Then {nth}");
        send(&alice, &room, &then).await;
        bob.sees_whatever_is_missing(&room, &then).await;
        let items = bob.run("timeline.open", json!({ "room": room })).await;
        let items = items["items"].as_array().unwrap();
        assert!(find(items, &format!("Kept {nth}")).is_none());
        assert_eq!(missing().await, nth + 1, "{way:?}");
    }
}

/// In a chat where messages go after an hour, the server says that one was sent two hours ago.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_doesnt_go_before_anybody_has_read_it() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    send(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    let hour = 60 * 60 * 1000;
    let picks = Picks::at(&to_bob, &alice_id);
    picks.next(Way::Older(2 * hour));
    let two = json!({ "room": room, "text": "Two", "disappearing": 3600 });
    alice.run("timeline.send", two).await;
    let seen = bob.sees_whatever_is_missing(&room, "Two").await;
    let ends = seen["expires_at"].as_i64().unwrap() - seen["at"].as_i64().unwrap();
    assert!(ends > 2 * hour, "{seen}");
    sleep(Duration::from_secs(3)).await;
    bob.sees_whatever_is_missing(&room, "Two").await;
}

/// The server says that Alice deleted something, before Bob has got it.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_deletes_what_isnt_here_yet() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    send(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    let picks = Picks::at(&to_bob, &alice_id);
    picks.next(Way::DeletedAhead);
    send(&alice, &room, "Don’t come").await;
    let id = picks.which(&Way::DeletedAhead).await;
    send(&alice, &room, "Three").await;
    bob.sees_whatever_is_missing(&room, "Three").await;
    picks.let_go(&id);
    send(&alice, &room, "Four").await;
    bob.sees_whatever_is_missing(&room, "Don’t come").await;
    sleep(Duration::from_secs(1)).await;
    bob.sees_whatever_is_missing(&room, "Don’t come").await;
}

/// The server is in trouble when Alice presses "Send". When the message goes out, it has no key for Carol, and
/// she can't read it. Alice hears of it then.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_got_no_key_is_named_when_the_message_goes_out() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((mut alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let claims = |request: &str| request.contains("/keys/claim");
    line.set(move |request| {
        let nothing = json!({ "one_time_keys": {}, "failures": {} });
        claims(request).then_some((200, nothing))
    });
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    bob.run("timeline.send", json!({ "room": room, "text": "From Bob" }))
        .await;
    alice.sees(&room, "From Bob").await;

    line.set(move |request| claims(request).then(|| (503, json!({}))));
    let sends = json!({ "room": room, "text": "For both" });
    alice.run("timeline.send", sends).await;
    while alice.events.try_recv().is_ok() {}
    line.set(move |request| {
        let nothing = json!({ "one_time_keys": {}, "failures": {} });
        claims(request).then_some((200, nothing))
    });
    let named = async {
        loop {
            let event = alice.events.recv().await.unwrap();
            if event.event == "trust.unreachable" {
                return event.data;
            }
        }
    };
    let named = tokio::time::timeout(Duration::from_secs(60), named).await;
    let named = named.expect("nobody says who can't read it");
    assert_eq!(named["room"], *room);
    assert_eq!(named["people"], json!([carol_id]));
    bob.sees(&room, "For both").await;
}
