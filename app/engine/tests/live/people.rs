//! A server that puts people into groups. What it says about members is taken from it as in every
//! Matrix app, but the keys of what is written next go only to people whom a member let in.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use matrix_sdk::{SqliteStateStore, StateStore};
use nacre_engine::vault::Vault;
use serde_json::{Value, json};

use super::{
    Anyone, Between, ByHand, Device, PASSWORD, find, forger::Liar, group, register, server,
};

pub(super) async fn code(device: &Device, command: &str, args: Value) -> &'static str {
    match device.engine.dispatch(command, args).await {
        Ok(_) => "fine",
        Err(error) => error.code,
    }
}

pub(super) async fn comes(person: &Device, room: &str) {
    person
        .until("the invitation", "rooms.list", json!({}), |list| {
            let all = list["rooms"].as_array().unwrap();
            all.iter()
                .any(|one| one["id"] == *room && one["invited"] == true)
        })
        .await;
    person.run("rooms.accept", json!({ "room": room })).await;
    person.run("timeline.open", json!({ "room": room })).await;
}

async fn are_there(who: &[&Device], room: &str, people: usize) {
    for one in who {
        one.until("the chat", "rooms.list", json!({}), |list| {
            let all = list["rooms"].as_array().unwrap();
            all.iter().any(|one| one["id"] == *room)
        })
        .await;
        let there = json!({ "room": room });
        one.until("everyone", "rooms.info", there, |info| {
            let all = info["people"].as_array().unwrap();
            all.iter().filter(|one| one["invited"] == false).count() == people
        })
        .await;
    }
}

async fn strangers(who: &Device, room: &str) -> Value {
    who.run("rooms.strangers", json!({ "room": room })).await["people"].clone()
}

/// The list of people can be newer than the words on who let them in.
async fn all_belong(who: &Device, room: &str) {
    who.until(
        "that all belong here",
        "rooms.strangers",
        json!({ "room": room }),
        |said| said["people"] == json!([]),
    )
    .await;
}

async fn says(who: &Device, room: &str, text: &str) -> &'static str {
    code(who, "timeline.send", json!({ "room": room, "text": text })).await
}

async fn never_reads(who: &Device, room: &str, text: &str) {
    tokio::time::sleep(Duration::from_secs(2)).await;
    let items = who.run("timeline.open", json!({ "room": room })).await;
    let read = find(items["items"].as_array().unwrap(), text);
    assert!(read.is_none(), "“{text}” was read");
}

/// An invitation without its signature is just what a server can make up: it can write any event in
/// anybody's name, and then its own person joins.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_gets_into_a_group_on_the_servers_word_alone() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    assert_eq!(says(&alice, &room, "Hello Bob").await, "fine");
    bob.sees(&room, "Hello Bob").await;
    assert_eq!(says(&bob, &room, "Hello Alice").await, "fine");
    alice.sees(&room, "Hello Alice").await;

    let forged = ByHand::new(&server, &alice_id).await;
    // It has what Alice signed before, and puts Eve's name into it.
    let place = format!("rooms/{room}/state/io.github.orion2809.people/{alice_id}");
    let mut said = forged.ask("GET", &place, Value::Null).await;
    let words = said["words"].as_str().unwrap();
    assert!(words.contains(&bob_id));
    said["words"] = words.replace(&bob_id, &eve_id).into();
    forged.ask("PUT", &place, said).await;
    let invite = json!({ "user_id": eve_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&eve, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    for one in [&alice, &bob] {
        assert_eq!(strangers(one, &room).await, json!([eve_id]));
        assert_eq!(says(one, &room, "Not for Eve").await, "not_let_in");
    }
    never_reads(&eve, &room, "Not for Eve").await;

    // Whom somebody in the group lets in belongs to it, for everyone, and believes the others.
    alice
        .run("rooms.remove", json!({ "room": room, "user": eve_id }))
        .await;
    let let_in = json!({ "room": room, "user": carol_id });
    alice.run("rooms.invite", let_in).await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    for one in [&alice, &bob, &carol] {
        all_belong(one, &room).await;
    }
    assert_eq!(says(&bob, &room, "Welcome Carol").await, "fine");
    carol.sees(&room, "Welcome Carol").await;
    assert_eq!(says(&carol, &room, "Thank you").await, "fine");
    for one in [&alice, &bob] {
        one.sees(&room, "Thank you").await;
    }

    // Carol was let in once. After she's out, that word doesn't bring her back.
    alice
        .run("rooms.remove", json!({ "room": room, "user": carol_id }))
        .await;
    // At once, so that nobody's app gets to look at the chat without her.
    let invite = json!({ "user_id": carol_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    for one in [&alice, &bob] {
        assert_eq!(strangers(one, &room).await, json!([carol_id]));
        assert_eq!(says(one, &room, "Not for Carol").await, "not_let_in");
    }
    never_reads(&carol, &room, "Not for Carol").await;

    // Whom somebody lets in again is in again, for everyone.
    let who = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", who.clone()).await;
    alice.run("rooms.invite", who.clone()).await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    for one in [&alice, &bob, &carol] {
        all_belong(one, &room).await;
    }
    assert_eq!(says(&bob, &room, "Welcome back").await, "fine");
    carol.sees(&room, "Welcome back").await;
    alice.run("rooms.remove", who).await;
    let invite = json!({ "user_id": carol_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&carol, &room).await;
    are_there(&[&alice], &room, 3).await;
    assert_eq!(strangers(&alice, &room).await, json!([carol_id]));

    // Alice knows better, and says so. That counts for her alone, also once something else has her app say anew
    // who is in the group.
    let belongs = json!({ "room": room, "people": [carol_id] });
    alice.run("rooms.they_belong", belongs).await;
    all_belong(&alice, &room).await;
    assert_eq!(says(&alice, &room, "It was me").await, "fine");
    carol.sees(&room, "It was me").await;
    let name = json!({ "room": room, "name": "Another name" });
    alice.run("rooms.change", name).await;
    bob.until("the new name", "rooms.list", json!({}), |list| {
        let all = list["rooms"].as_array().unwrap();
        all.iter().any(|one| one["name"] == "Another name")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(strangers(&bob, &room).await, json!([carol_id]));
    assert_eq!(says(&bob, &room, "Still not").await, "not_let_in");
    all_belong(&alice, &room).await;
}

/// Somebody was let in again and said no. Then the server invites them once more, at once.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_declined_is_out() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    assert_eq!(says(&alice, &room, "Hello").await, "fine");
    bob.sees(&room, "Hello").await;
    let forged = ByHand::new(&server, &alice_id).await;
    let who = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", who.clone()).await;
    are_there(&[&alice, &bob], &room, 2).await;
    alice.run("rooms.invite", who).await;
    let invited = |list: &Value| {
        let all = list["rooms"].as_array().unwrap();
        all.iter()
            .any(|one| one["id"] == *room && one["invited"] == true)
    };
    carol
        .until("the invitation", "rooms.list", json!({}), invited)
        .await;
    carol.run("rooms.leave", json!({ "room": room })).await;
    let invite = json!({ "user_id": carol_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    for one in [&alice, &bob] {
        one.until(
            "that nobody let Carol in",
            "rooms.strangers",
            json!({ "room": room }),
            |said| said["people"] == json!([carol_id]),
        )
        .await;
    }
}

/// Alice takes Carol out, and the server doesn't tell Bob. He would go on writing to her.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_cant_hide_that_somebody_is_out() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _), (dan, dan_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol"),
        register(&server, "dan")
    );
    let (erin, erin_id, _) = register(&server, "erin").await;
    let people = [
        (&bob, &*bob_id),
        (&carol, &*carol_id),
        (&dan, &*dan_id),
        (&erin, &*erin_id),
    ];
    let room = group(&alice, &people).await;
    // Bob has his invitation from Alice, and Dan may take people out, too.
    let admin = json!({ "room": room, "user": dan_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    for one in [&bob, &dan] {
        let there = json!({ "room": room });
        one.until("the new admin", "rooms.info", there, |info| {
            let all = info["people"].as_array().unwrap();
            all.iter()
                .any(|one| one["user_id"] == *dan_id && one["admin"] == true)
        })
        .await;
    }
    assert_eq!(says(&bob, &room, "Hello").await, "fine");
    carol.sees(&room, "Hello").await;

    let hidden = [carol_id.clone(), dan_id.clone(), erin_id.clone()];
    to_bob.tell(move |_, answer| {
        fn hide(answer: &mut Value, who: &[String]) {
            let is_news = |one: &Value| {
                one["type"] == "m.room.member"
                    && who.iter().any(|user| one["state_key"] == **user)
                    && one["content"]["membership"] != "join"
            };
            match answer {
                Value::Array(all) => {
                    all.retain(|one| !is_news(one));
                    all.iter_mut().for_each(|one| hide(one, who));
                }
                Value::Object(all) => all.values_mut().for_each(|one| hide(one, who)),
                _ => (),
            }
        }
        hide(answer, &hidden);
    });
    // One is taken out by whoever invited Bob, one by the other admin, and that one goes.
    alice
        .run("rooms.remove", json!({ "room": room, "user": carol_id }))
        .await;
    dan.run("rooms.remove", json!({ "room": room, "user": erin_id }))
        .await;
    dan.run("rooms.leave", json!({ "room": room })).await;
    let there = json!({ "room": room });
    bob.until("that all three are out", "rooms.strangers", there, |said| {
        let mut out: Vec<_> = said["people"].as_array().unwrap().iter().collect();
        out.sort_by_key(|one| one.to_string());
        out == [&json!(carol_id), &json!(dan_id), &json!(erin_id)]
    })
    .await;
    assert_eq!(says(&bob, &room, "Not for them").await, "not_let_in");
}

/// The server says to everybody that Carol is still in the group, also to Alice, who took her out.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_cant_keep_somebody_in_for_everybody() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    assert_eq!(says(&bob, &room, "Hello").await, "fine");
    carol.sees(&room, "Hello").await;
    // Yes, and nothing happens. And it was long before she came, if anybody asks.
    line.set(|request| {
        if request.contains("/kick") {
            return Some((200, json!({})));
        }
        let asks = request.starts_with("GET") && request.contains("/state/m.room.member/");
        asks.then(|| (200, json!({ "origin_server_ts": 1 })))
    });
    let who = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", who).await;
    for one in [&alice, &bob] {
        let there = json!({ "room": room });
        one.until("that Carol is out", "rooms.strangers", there, |said| {
            said["people"] == json!([carol_id])
        })
        .await;
        assert_eq!(says(one, &room, "Not for Carol").await, "not_let_in");
    }
    never_reads(&carol, &room, "Not for Carol").await;
}

/// The server doesn't take the word that somebody is out, nor what Alice signs about it, and shows her to Bob as
/// before. Then the next message says it.
#[tokio::test(flavor = "multi_thread")]
async fn each_message_says_who_is_out() {
    let Some(server) = server() else { return };
    let (line, to_bob) = (Between::new(&server).await, Liar::new(&server).await);
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    assert_eq!(says(&bob, &room, "Hello").await, "fine");
    carol.sees(&room, "Hello").await;
    let hidden = carol_id.clone();
    to_bob.tell(move |_, answer| {
        fn hide(answer: &mut Value, who: &str) {
            let is_news = |one: &Value| {
                one["type"] == "m.room.member"
                    && one["state_key"] == *who
                    && one["content"]["membership"] != "join"
            };
            match answer {
                Value::Array(all) => {
                    all.retain(|one| !is_news(one));
                    all.iter_mut().for_each(|one| hide(one, who));
                }
                Value::Object(all) => all.values_mut().for_each(|one| hide(one, who)),
                _ => (),
            }
        }
        hide(answer, &hidden);
    });
    let refuse = |request: &str| {
        let is_word = [
            "/send/",
            "/sendToDevice/",
            "/state/io.github.orion2809.people",
        ]
        .iter()
        .any(|kind| request.contains(kind));
        let no = json!({ "errcode": "M_FORBIDDEN", "error": "No" });
        is_word.then_some((403, no))
    };
    line.set(refuse);
    let who = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", who).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let there = json!({ "room": room });
    let strangers = bob.run("rooms.strangers", there.clone()).await;
    assert_eq!(
        strangers["people"],
        json!([]),
        "Bob has heard of it already"
    );
    line.set(|_| None);
    assert_eq!(says(&alice, &room, "Only for Bob").await, "fine");
    bob.sees(&room, "Only for Bob").await;
    let strangers = bob.run("rooms.strangers", there).await;
    assert_eq!(strangers["people"], json!([carol_id]));
    assert_eq!(says(&bob, &room, "Not for Carol").await, "not_let_in");
}

/// Mallory is no admin, and tells everybody that Bob is out.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_cant_say_that_somebody_is_out() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), mallory) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Anyone::new(&server)
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let out = json!({ "user": bob_id, "at": now.as_millis() as u64 });
    mallory.send(&room, "io.github.orion2809.out", out).await;
    let words = json!({ "msgtype": "m.text", "body": "Bob is out" });
    mallory.send(&room, "m.room.message", words).await;
    alice.sees(&room, "Bob is out").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    all_belong(&alice, &room).await;
    // Nor in what she signs, where the time could stand without the word itself.
    let words =
        json!({ "people": { &bob_id: [0, 0, 0, ""] }, "gone": now.as_millis().to_string() });
    let words = words.to_string();
    let id = matrix_sdk::ruma::RoomId::parse(&room).unwrap();
    let encryption = mallory.client.encryption();
    let signature = encryption.sign_words(&id, &words).await.unwrap();
    let content = json!({ "words": words, "signature": signature });
    let hers = mallory.client.get_room(&id).unwrap();
    hers.send_state_event_raw("io.github.orion2809.people", &mallory.user, content)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(strangers(&alice, &room).await, json!([]));
    all_belong(&alice, &room).await;
    assert_eq!(says(&alice, &room, "No, he isn't").await, "fine");
    bob.sees(&room, "No, he isn't").await;
}

/// Mallory was an admin and invited Bob, so Bob goes by what she says. Then Alice takes her out.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_out_says_of_nobody_that_they_are() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), mallory) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Anyone::new(&server)
    );
    let room = group(&alice, &[]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    let admin = json!({ "room": room, "user": mallory.user, "admin": true });
    alice.run("rooms.set_role", admin).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let id = matrix_sdk::ruma::RoomId::parse(&room).unwrap();
    let hers = mallory.client.get_room(&id).unwrap();
    let who = matrix_sdk::ruma::UserId::parse(&bob_id).unwrap();
    hers.invite_user_by_id(&who).await.unwrap();
    comes(&bob, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    // Her app doesn't say who is in the group, so Bob does.
    let people = json!({ "room": room, "people": [alice_id, mallory.user] });
    bob.run("rooms.they_belong", people).await;
    all_belong(&bob, &room).await;

    let who = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.remove", who).await;
    are_there(&[&bob], &room, 2).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let at = now.as_millis() as u64;
    for at in [at, at - 5_000] {
        let out = json!({ "room": room, "user": alice_id, "at": at });
        mallory.note(&bob_id, "io.github.orion2809.out", out).await;
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(strangers(&bob, &room).await, json!([]));
}

/// Somebody came and went twice, and the admin who invites them now has heard of it only once.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_who_was_away_can_invite_somebody_again() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let admin = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    let there = json!({ "room": room });
    bob.until("his role", "rooms.info", there, |info| {
        let all = info["people"].as_array().unwrap();
        all.iter()
            .any(|one| one["user_id"] == *bob_id && one["admin"] == true)
    })
    .await;

    // He's away, and so much is said meanwhile that he gets only the end of it.
    line.set(|_| Some((502, json!({}))));
    let who = json!({ "room": room, "user": carol_id });
    for _ in 0..2 {
        alice.run("rooms.remove", who.clone()).await;
        alice.run("rooms.invite", who.clone()).await;
        comes(&carol, &room).await;
    }
    alice.run("rooms.remove", who.clone()).await;
    for number in 0..30 {
        assert_eq!(
            says(&alice, &room, &format!("Number {number}")).await,
            "fine"
        );
    }
    line.set(|_| None);
    are_there(&[&bob], &room, 2).await;

    bob.run("rooms.invite", who).await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    all_belong(&alice, &room).await;
    assert_eq!(says(&alice, &room, "Welcome back").await, "fine");
    carol.sees(&room, "Welcome back").await;
}

/// An admin says whom they let in before that person is there. Once the admin is out, that word brings
/// nobody in any more.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_out_lets_nobody_in_who_comes_later() {
    comes_after_whoever_said_so(false, false).await;
}

/// The same with somebody who was in the group before.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_out_lets_nobody_in_who_comes_back_later() {
    comes_after_whoever_said_so(true, false).await;
}

/// The same while the server tells Alice only after the removal who is there.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_out_lets_nobody_in_while_the_server_says_nothing() {
    comes_after_whoever_said_so(true, true).await;
}

async fn comes_after_whoever_said_so(was_here: bool, is_silent: bool) {
    let Some(server) = server() else { return };
    let (line, alices) = (Between::new(&server).await, Between::new(&server).await);
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&alices.address, "alice"),
        register(&server, "bob"),
        register(&line.address, "carol"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let admin = json!({ "room": room, "user": carol_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    let there = json!({ "room": room });
    carol
        .until("her role", "rooms.info", there, |info| {
            let all = info["people"].as_array().unwrap();
            all.iter()
                .any(|one| one["user_id"] == *carol_id && one["admin"] == true)
        })
        .await;

    if was_here {
        let who = json!({ "room": room, "user": eve_id });
        alice.run("rooms.invite", who.clone()).await;
        comes(&eve, &room).await;
        are_there(&[&alice, &bob, &carol], &room, 4).await;
        alice.run("rooms.remove", who.clone()).await;
        are_there(&[&alice, &bob, &carol], &room, 3).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        if is_silent {
            // After a removal the server is asked anew who is there.
            alices.set(|request| request.contains("/members").then(|| (502, json!({}))));
            alice.run("rooms.remove", who).await;
        }
    }

    // The invitation never gets to the server, but her word does.
    line.set(|request| request.contains("/invite").then(|| (502, json!({}))));
    let who = json!({ "room": room, "user": eve_id });
    assert_ne!(code(&carol, "rooms.invite", who).await, "fine");
    let forged = ByHand::new(&server, &alice_id).await;
    let place = format!("rooms/{room}/state/io.github.orion2809.people/{carol_id}");
    let said = forged.ask("GET", &place, Value::Null).await;
    let said: Value = serde_json::from_str(said["words"].as_str().unwrap()).unwrap();
    let how_often = &said["people"][&eve_id];
    assert!(how_often[0].as_u64() > how_often[1].as_u64(), "{said:#}");
    // They have read it.
    for one in [&alice, &bob] {
        assert_eq!(says(one, &room, "Is anybody coming?").await, "fine");
    }

    let carol_is_out = json!({ "room": room, "user": carol_id });
    alice.run("rooms.remove", carol_is_out).await;
    alices.set(|_| None);
    are_there(&[&alice, &bob], &room, 2).await;
    let invite = json!({ "user_id": eve_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&eve, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    for one in [&alice, &bob] {
        assert_eq!(strangers(one, &room).await, json!([eve_id]));
        assert_eq!(says(one, &room, "Not for Eve").await, "not_let_in");
    }
    never_reads(&eve, &room, "Not for Eve").await;
}

/// The list of chats for two is the server's, and so is the word on who left. With both, a group would
/// look like a chat with somebody of its own, and nobody would ask who let them in.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_makes_no_chat_for_two_of_a_group() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let forged = ByHand::new(&server, &alice_id).await;
    let invite = json!({ "user_id": eve_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&eve, &room).await;
    for one in [&bob_id, &carol_id] {
        let who = json!({ "user_id": one });
        forged.ask("POST", &format!("rooms/{room}/kick"), who).await;
    }
    let list = format!("user/{alice_id}/account_data/m.direct");
    forged.ask("PUT", &list, json!({ &eve_id: [room] })).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let all = alice.run("rooms.list", json!({})).await;
    let all = all["rooms"].as_array().unwrap();
    let one = all.iter().find(|one| one["id"] == *room).unwrap();
    assert!(one["contact"].is_null(), "{one}");
    are_there(&[&alice], &room, 2).await;
    assert_eq!(strangers(&alice, &room).await, json!([eve_id]));
    assert_eq!(says(&alice, &room, "Not for Eve").await, "not_let_in");
    never_reads(&eve, &room, "Not for Eve").await;
}

/// Bob's device never got Carol's keys. So all that it knows of her is an address, and that says nothing
/// to whoever comes next: the server could show them somebody else under it.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_vouches_for_an_address_alone() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _), (dan, dan_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol"),
        register(&server, "dan")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let admin = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    let hidden = carol_id.clone();
    to_bob.tell(move |path, answer| {
        if path.contains("/keys/query") {
            for kind in answer.as_object_mut().unwrap().values_mut() {
                if let Some(users) = kind.as_object_mut() {
                    users.remove(&hidden);
                }
            }
        }
    });
    let who = json!({ "room": room, "user": carol_id });
    alice.run("rooms.invite", who).await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    all_belong(&bob, &room).await;

    let there = json!({ "room": room });
    bob.until("his role", "rooms.info", there, |info| {
        let all = info["people"].as_array().unwrap();
        all.iter()
            .any(|one| one["user_id"] == *bob_id && one["admin"] == true)
    })
    .await;
    let who = json!({ "room": room, "user": dan_id });
    bob.run("rooms.invite", who).await;
    let by_hand = ByHand::new(&server, &bob_id).await;
    let place = format!("rooms/{room}/state/io.github.orion2809.people/{bob_id}");
    let said = by_hand.ask("GET", &place, Value::Null).await;
    let words: Value = serde_json::from_str(said["words"].as_str().unwrap()).unwrap();
    // The first number says how often somebody let them in.
    let is_in = |user: &String| words["people"][user][0].as_u64().unwrap_or(0) > 0;
    assert!(is_in(&dan_id), "{words}");
    assert!(!is_in(&carol_id), "{words}");
    // Alice knows her, and says so.
    comes(&dan, &room).await;
    are_there(&[&dan], &room, 4).await;
    all_belong(&dan, &room).await;
    assert_eq!(says(&dan, &room, "Hello Carol").await, "fine");
    carol.sees(&room, "Hello Carol").await;
}

/// The other devices of someone who accepted an invitation didn't see it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_knows_who_belongs_in_a_group() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, recovery), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    assert_eq!(says(&bob, &room, "From the phone").await, "fine");
    // It's noted a moment later.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let laptop = Device::new().await;
    let login = json!({ "server": server, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", login).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    laptop
        .until("the group", "rooms.list", json!({}), |list| {
            let all = list["rooms"].as_array().unwrap();
            all.iter().any(|one| one["id"] == *room)
        })
        .await;
    laptop.run("timeline.open", json!({ "room": room })).await;
    are_there(&[&laptop], &room, 3).await;
    all_belong(&laptop, &room).await;
    assert_eq!(says(&laptop, &room, "From the laptop").await, "fine");
    carol.sees(&room, "From the laptop").await;

    // And it knows who doesn't.
    let forged = ByHand::new(&server, &bob_id).await;
    let promoted = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", promoted).await;
    forged
        .ask(
            "POST",
            &format!("rooms/{room}/invite"),
            json!({ "user_id": eve_id }),
        )
        .await;
    comes(&eve, &room).await;
    are_there(&[&laptop, &carol], &room, 4).await;
    for one in [&laptop, &carol] {
        assert_eq!(strangers(one, &room).await, json!([eve_id]));
    }
    assert_eq!(says(&laptop, &room, "Not for Eve").await, "not_let_in");
}

/// The app is closed, and comes back in the version that keeps books of who belongs in a group.
async fn gets_books(alice: Device, meanwhile: impl Future<Output = ()>) -> Device {
    let dir = alice._dir.path().to_owned();
    let secret = alice.secret.clone();
    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    alice.run("app.lock", json!({})).await;
    let Device { engine, _dir, .. } = alice;
    drop(engine);
    meanwhile.await;
    {
        let copy = tempfile::tempdir().unwrap();
        std::fs::copy(dir.join("vault.json"), copy.path().join("vault.json")).unwrap();
        let vault = Vault::new(copy.path(), secret.clone()).unwrap();
        let key = vault.open(Some("2718281")).unwrap();
        let store = SqliteStateStore::open_with_key(dir.join("store"), Some(&*key))
            .await
            .unwrap();
        let had = store.remove_custom_value(b"nacre.let_in").await.unwrap();
        let starts_with = b"nacre.let_in.starts_with";
        store.remove_custom_value(starts_with).await.unwrap();
        assert!(had.is_some());
        // An app of that time didn't note that it has to stay.
        let (here, there) = (
            copy.path().join("session.sealed"),
            dir.join("session.sealed"),
        );
        std::fs::copy(&there, &here).unwrap();
        let mut saved: Value = vault.load(&key, "session").unwrap().unwrap();
        saved["must_stay"] = json!([]);
        vault.save(&key, "session", &saved).unwrap();
        std::fs::copy(&here, &there).unwrap();
    }
    let engine = nacre_engine::Engine::new(&dir, secret.clone()).unwrap();
    let alice = Device {
        events: engine.events(),
        engine,
        secret,
        _dir,
    };
    alice.run("app.start", json!({})).await;
    alice
        .run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    alice
}

/// Bob was taken out while Alice's app was closed, and then she updates it. Her list from before still has him
/// for a moment.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_left_before_the_update_is_out() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let forged = ByHand::new(&server, &alice_id).await;
    let made = json!({
        "name": "Old friends", "preset": "private_chat", "invite": [bob_id],
        "initial_state": [{
            "type": "m.room.encryption", "state_key": "",
            "content": { "algorithm": "m.megolm.v1.aes-sha2" },
        }],
    });
    let made = forged.ask("POST", "createRoom", made).await;
    let room = made["room_id"].as_str().unwrap().to_owned();
    comes(&bob, &room).await;
    are_there(&[&alice], &room, 2).await;
    let him = json!({ "user_id": bob_id });
    let alice = gets_books(alice, async {
        let kick = format!("rooms/{room}/kick");
        forged.ask("POST", &kick, him.clone()).await;
        tokio::time::sleep(crate::Duration::from_secs(4)).await;
    })
    .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    are_there(&[&alice], &room, 1).await;

    // The server brings him back.
    let invite = format!("rooms/{room}/invite");
    forged.ask("POST", &invite, him).await;
    comes(&bob, &room).await;
    are_there(&[&alice], &room, 2).await;
    assert_eq!(strangers(&alice, &room).await, json!([bob_id]));
}

/// Groups from before anyone signed whom they let in stay as they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_from_before_goes_on() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "eve")
    );
    // An app of that time made it.
    let forged = ByHand::new(&server, &alice_id).await;
    let made = json!({
        "name": "Old friends", "preset": "private_chat", "invite": [bob_id],
        "initial_state": [{
            "type": "m.room.encryption", "state_key": "",
            "content": { "algorithm": "m.megolm.v1.aes-sha2" },
        }],
    });
    let made = forged.ask("POST", "createRoom", made).await;
    let room = made["room_id"].as_str().unwrap().to_owned();
    comes(&bob, &room).await;
    are_there(&[&alice, &bob], &room, 2).await;
    assert_eq!(strangers(&alice, &room).await, json!([bob_id]));

    let alice = gets_books(alice, async {}).await;
    alice.run("timeline.open", json!({ "room": room })).await;
    are_there(&[&alice], &room, 2).await;
    all_belong(&alice, &room).await;
    assert_eq!(says(&alice, &room, "As before").await, "fine");
    bob.sees(&room, "As before").await;

    // Whoever comes now needs somebody who lets them in. That can be anyone, once an admin has the new app.
    let roles = format!("rooms/{room}/state/m.room.power_levels/");
    while forged.ask("GET", &roles, Value::Null).await["events"]["io.github.orion2809.people"] != 0
    {
        tokio::time::sleep(crate::Duration::from_millis(300)).await;
    }
    bob.run("rooms.invite", json!({ "room": room, "user": carol_id }))
        .await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    for one in [&alice, &bob, &carol] {
        all_belong(one, &room).await;
    }
    let invite = json!({ "user_id": eve_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&eve, &room).await;
    are_there(&[&alice, &bob, &carol], &room, 4).await;
    for one in [&alice, &bob, &carol] {
        assert_eq!(strangers(one, &room).await, json!([eve_id]));
    }
}

/// Whoever comes into a group sees most people in it for the first time, and has only the server to
/// ask who they are. Whoever let them in knows some of them already.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_joins_hears_from_the_others_who_somebody_is() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&carol, &carol_id)]).await;
    let invite = json!({ "room": room, "user": bob_id });
    alice.run("rooms.invite", invite).await;
    // Alice's app is closed, and what the server shows as Carol has other keys from now on.
    alice
        .run("app.set_passcode", json!({ "passcode": "2718281" }))
        .await;
    alice.run("app.lock", json!({})).await;
    let start_over = json!({ "password": PASSWORD });
    carol.run("trust.start_over", start_over).await;
    carol.run("trust.create_recovery", json!({})).await;

    comes(&bob, &room).await;
    are_there(&[&bob], &room, 3).await;
    let args = json!({ "room": room });
    let shown = bob
        .until("the other Carol", "trust.changed", args, |changed| {
            changed["people"][0]["user"] == *carol_id
        })
        .await;
    assert_eq!(shown["people"][0]["otherwise"], true, "{shown:#}");
    assert_eq!(shown["people"][0]["again"], false, "{shown:#}");
    assert_eq!(shown["people"].as_array().unwrap().len(), 1);
    all_belong(&bob, &room).await;
    // What Bob's own app notes about her doesn't settle it.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let later = bob.run("trust.changed", json!({ "room": room })).await;
    assert_eq!(later["people"], shown["people"]);
    assert_eq!(says(&bob, &room, "Who are you?").await, "identity_changed");
    never_reads(&carol, &room, "Who are you?").await;

    let accept = json!({ "user": carol_id, "identity": shown["people"][0]["identity"] });
    bob.run("trust.accept_identity", accept).await;
    let changed = bob.run("trust.changed", json!({ "room": room })).await;
    assert_eq!(changed["people"], json!([]));
    assert_eq!(says(&bob, &room, "I asked you").await, "fine");
    carol.sees(&room, "I asked you").await;
}

/// Alice let everybody in, and then she goes. Bob knows from her who Carol is, and that still counts when he lets
/// somebody in after that.
#[tokio::test(flavor = "multi_thread")]
async fn those_who_stay_still_vouch_for_each_other() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _), (dave, dave_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol"),
        register(&server, "dave")
    );
    // Bob hears who Carol is only some time after he has come in.
    let carols = carol_id.clone();
    to_bob.tell(move |path, answer| {
        if let Some(answer) = answer
            .as_object_mut()
            .filter(|_| path.contains("/keys/query"))
        {
            for keys in answer.values_mut().filter_map(Value::as_object_mut) {
                keys.remove(&carols);
            }
        }
    });
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    all_belong(&bob, &room).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    to_bob.be_honest();
    let admin = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    alice.run("rooms.leave", json!({ "room": room })).await;
    are_there(&[&bob, &carol], &room, 2).await;

    let invite = json!({ "room": room, "user": dave_id });
    bob.run("rooms.invite", invite).await;
    comes(&dave, &room).await;
    are_there(&[&bob, &carol, &dave], &room, 3).await;
    all_belong(&dave, &room).await;
    all_belong(&carol, &room).await;
    assert_eq!(says(&dave, &room, "Here I am").await, "fine");
    carol.sees(&room, "Here I am").await;
}

/// Alice has read that somebody else becomes an admin when she goes.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_becomes_an_admin_whom_the_last_one_hasnt_read() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    let info = alice.run("rooms.info", json!({ "room": room })).await;
    let heir = info["heir"].as_str().unwrap().to_owned();
    let other = [bob_id.as_str(), carol_id.as_str()]
        .into_iter()
        .find(|one| *one != heir);
    let leave = json!({ "room": room, "heir": other });
    let error = alice.engine.dispatch("rooms.leave", leave).await;
    let error = error.unwrap_err();
    assert_eq!(error.code, "heir_changed");
    assert!(error.to_string().contains(&heir), "{error}");
    let leave = json!({ "room": room, "heir": heir });
    alice.run("rooms.leave", leave).await;
    let stays = if heir == *bob_id { &bob } else { &carol };
    let args = json!({ "room": room });
    stays
        .until("that they're an admin", "rooms.info", args, |info| {
            let mut all = info["people"].as_array().unwrap().iter();
            all.any(|one| one["user_id"] == *heir && one["admin"] == true)
        })
        .await;
}

/// Carol has other keys, and Bob hasn't looked at that yet. So he doesn't tell the others that it's her.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_vouches_for_a_change_they_havent_looked_at() {
    let Some(server) = server() else { return };
    let ((bob, bob_id, _), (carol, carol_id, _), (dave, dave_id, _), (_, eve_id, _)) = tokio::join!(
        register(&server, "bob"),
        register(&server, "carol"),
        register(&server, "dave"),
        register(&server, "eve")
    );
    let room = group(&bob, &[(&carol, &carol_id)]).await;
    let hand = ByHand::new(&server, &bob_id).await;
    // As whom Bob knows Carol, once he has let in this person.
    let carols = async |somebody: &str| {
        let words = format!("rooms/{room}/state/io.github.orion2809.people/{bob_id}");
        let since = Instant::now();
        loop {
            let said = hand.ask("GET", &words, json!({})).await;
            let said: Value = serde_json::from_str(said["words"].as_str().unwrap()).unwrap();
            if said["people"][somebody].is_array() {
                return said["people"][&carol_id][3].clone();
            }
            assert!(since.elapsed() < Duration::from_secs(20), "{said:#}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let first = carols(&carol_id).await;
    assert!(first != "", "{first}");

    let start_over = json!({ "password": PASSWORD });
    carol.run("trust.start_over", start_over).await;
    carol.run("trust.create_recovery", json!({})).await;
    let args = json!({ "room": room });
    let shown = bob
        .until("the other Carol", "trust.changed", args, |changed| {
            changed["people"][0]["user"] == *carol_id
        })
        .await;
    let invite = |user: &str| json!({ "room": room, "user": user });
    bob.run("rooms.invite", invite(&dave_id)).await;
    let now = carols(&dave_id).await;
    assert!(now.is_null() || now == "" || now == first, "{now}");
    comes(&dave, &room).await;

    let accept = json!({ "user": carol_id, "identity": shown["people"][0]["identity"] });
    bob.run("trust.accept_identity", accept).await;
    bob.run("rooms.invite", invite(&eve_id)).await;
    let now = carols(&eve_id).await;
    assert!(now.is_string() && now != "" && now != first, "{now}");
}

/// Looking at a group with somebody whom nobody let in must not ask the server the same again and again.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_is_asked_about_a_stranger_once() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&liar.address, "bob"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let forged = ByHand::new(&server, &alice_id).await;
    let invite = json!({ "user_id": eve_id });
    let place = format!("rooms/{room}/invite");
    forged.ask("POST", &place, invite).await;
    comes(&eve, &room).await;
    are_there(&[&bob], &room, 3).await;
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    liar.tell(move |path, _| {
        if path.contains("/state/io.github.orion2809.people/") {
            count.fetch_add(1, Ordering::Relaxed);
        }
    });
    for _ in 0..4 {
        assert_eq!(strangers(&bob, &room).await, json!([eve_id]));
        assert_eq!(says(&bob, &room, "Not for Eve").await, "not_let_in");
    }
    // Once for each of the two who may let people in.
    assert!(asked.load(Ordering::Relaxed) <= 2, "{asked:?}");
}

/// It was written without a line, and refused once the line was back. When the stranger has gone, nobody
/// has to press “Try again”.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_because_of_a_stranger_goes_when_they_have_gone() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    assert_eq!(says(&bob, &room, "Hello Alice").await, "fine");
    alice.sees(&room, "Hello Alice").await;

    line.set(|path| path.contains("/send/").then(|| (502, json!({}))));
    assert_eq!(says(&bob, &room, "Not for Eve").await, "fine");
    let forged = ByHand::new(&server, &alice_id).await;
    let invite = json!({ "user_id": eve_id });
    forged
        .ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    comes(&eve, &room).await;
    are_there(&[&alice, &bob], &room, 3).await;
    line.set(|_| None);
    bob.until(
        "that it isn't sent",
        "timeline.open",
        json!({ "room": room }),
        |chat| {
            let all = chat["items"].as_array().unwrap();
            all.iter().any(|item| item["problem"] == "not_let_in")
        },
    )
    .await;
    never_reads(&eve, &room, "Not for Eve").await;
    never_reads(&alice, &room, "Not for Eve").await;

    alice
        .run("rooms.remove", json!({ "room": room, "user": eve_id }))
        .await;
    alice.sees(&room, "Not for Eve").await;
    never_reads(&eve, &room, "Not for Eve").await;
}

/// Whoever lets somebody in is told that they see only what is written from then on.
#[tokio::test(flavor = "multi_thread")]
async fn what_waited_doesnt_go_to_somebody_who_joined_since() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _), (dave, dave_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "carol"),
        register(&server, "dave")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    line.set(|path| path.contains("/send/").then(|| (502, json!({}))));
    assert_eq!(says(&bob, &room, "About Carol").await, "fine");
    assert_eq!(says(&bob, &room, "And more").await, "fine");
    // By more than clocks can differ.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let invite = json!({ "room": room, "user": carol_id });
    alice.run("rooms.invite", invite).await;
    comes(&carol, &room).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    line.set(|_| None);
    let waiting = |chat: &Value| {
        let all = chat["items"].as_array().unwrap();
        let mut waiting = all.iter().filter(|item| item["problem"] == "joined_since");
        let first = waiting.next()?;
        waiting.next().map(|_| first["transaction"].clone())
    };
    let open = json!({ "room": room });
    let chat = bob
        .until("that both wait", "timeline.open", open, |chat| {
            waiting(chat).is_some()
        })
        .await;
    never_reads(&carol, &room, "About Carol").await;
    // What is written now goes to all of them.
    assert_eq!(says(&bob, &room, "Hello Carol").await, "fine");
    carol.sees(&room, "Hello Carol").await;

    // Bob has read that somebody came in. That was Carol, and nobody has told him of Dave.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let invite = json!({ "room": room, "user": dave_id });
    alice.run("rooms.invite", invite).await;
    comes(&dave, &room).await;
    are_there(&[&alice, &bob, &carol, &dave], &room, 4).await;
    let again = json!({ "room": room, "transaction": waiting(&chat) });
    bob.run("timeline.retry", again.clone()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    never_reads(&dave, &room, "About Carol").await;
    never_reads(&carol, &room, "About Carol").await;
    let open = json!({ "room": room });
    bob.until("that both wait once more", "timeline.open", open, |chat| {
        waiting(chat).is_some()
    })
    .await;
    bob.run("timeline.retry", again).await;
    dave.sees(&room, "About Carol").await;
    carol.sees(&room, "About Carol").await;
    alice.sees(&room, "About Carol").await;
    // One press is enough for all that waited for this.
    carol.sees(&room, "And more").await;
    // In the order in which they were written.
    let chat = carol.run("timeline.open", json!({ "room": room })).await;
    let all = chat["items"].as_array().unwrap();
    let at = |text: &str| all.iter().position(|one| one["text"] == *text).unwrap();
    assert!(at("About Carol") < at("And more"), "{chat:#}");
}

/// One member could leave entry after entry in a group, and every new device would have to fetch all of them.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_leaves_entries_without_end() {
    const CALL: &str = "org.matrix.msc3401.call.member";
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let hand = ByHand::new(&server, &bob_id).await;
    let leave = async |kind: &str, key: String, content: Value| {
        let answer = matrix_sdk::reqwest::Client::new()
            .put(format!(
                "{server}/_matrix/client/v3/rooms/{room}/state/{kind}/{key}"
            ))
            .bearer_auth(&hand.token)
            .body(content.to_string())
            .send()
            .await
            .unwrap();
        answer.status().as_u16()
    };
    for number in 0..3 {
        let key = format!("_{bob_id}_{number}_m.call");
        assert_eq!(
            leave(CALL, key, json!({ "application": "m.call" })).await,
            403
        );
        assert_eq!(leave(CALL, format!("x{number}"), json!({})).await, 403);
        let kind = "io.github.orion2809.people";
        assert_eq!(leave(kind, format!("x{number}"), json!({})).await, 403);
    }
    // What the app itself needs goes on.
    let device = hand.ask("GET", "account/whoami", Value::Null).await["device_id"].clone();
    let mine = || format!("_{bob_id}_{}_m.call", device.as_str().unwrap());
    let long = json!({ "application": "a".repeat(5000) });
    assert_eq!(leave(CALL, mine(), long).await, 403);
    assert_eq!(leave(CALL, mine(), json!({})).await, 200);
    assert_eq!(says(&alice, &room, "Hello").await, "fine");
}

/// Carol made the group and is the only one who can say whom she let in. Then she starts over, and Alice looks at
/// it and goes on. Nobody is asked about Bob, who can't be called a stranger because of that.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_starts_over_keeps_whom_they_let_in() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    // Alice lost a tablet once. Since then she doesn't go by what the server holds of her own words.
    let tablet = crate::fresh::signs_in(&server, &alice_id, &recovery).await;
    let id = tablet.run("app.state", json!({})).await["device_id"].clone();
    alice
        .until("the tablet", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 2
        })
        .await;
    let remove = json!({ "device": id, "password": PASSWORD });
    alice.run("trust.remove_device", remove).await;
    let room = group(&carol, &[(&alice, &alice_id), (&bob, &bob_id)]).await;
    are_there(&[&alice, &bob, &carol], &room, 3).await;
    all_belong(&alice, &room).await;
    all_belong(&bob, &room).await;

    let password = json!({ "password": PASSWORD });
    carol.run("trust.start_over", password).await;
    carol.run("trust.create_recovery", json!({})).await;
    let there = json!({ "room": room });
    for one in [&alice, &bob] {
        let changed = one
            .until("the change", "trust.changed", there.clone(), |changed| {
                changed["people"][0]["user"] == *carol_id
            })
            .await;
        let identity = changed["people"][0]["identity"].clone();
        let accept = json!({ "user": carol_id, "identity": identity });
        one.run("trust.accept_identity", accept).await;
    }
    for (one, text) in [
        (&alice, "Alice goes on"),
        (&bob, "Bob goes on"),
        (&carol, "So does Carol"),
    ] {
        assert_eq!(strangers(one, &room).await, json!([]));
        assert_eq!(says(one, &room, text).await, "fine");
        for other in [&alice, &bob, &carol] {
            other.sees(&room, text).await;
        }
    }
    // Later, too, when all have heard everything.
    tokio::time::sleep(Duration::from_secs(6)).await;
    for one in [&alice, &bob, &carol] {
        assert_eq!(strangers(one, &room).await, json!([]));
    }
}

/// Her phone was stolen. She signs in on a new one, and removes the other before anything else. What that one noted
/// counts for nothing any more then, and nobody else can tell the new one who is in her groups.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_removes_a_lost_phone_at_once_still_knows_her_groups() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let mut rooms = Vec::new();
    for _ in 0..6 {
        rooms.push(group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await);
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let lost = alice.run("app.state", json!({})).await["device_id"].clone();
    drop(alice);

    let phone = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    phone.run("account.login", sign_in).await;
    phone
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let remove = json!({ "device": lost, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    for room in &rooms {
        all_belong(&phone, room).await;
        phone.run("timeline.open", json!({ "room": room })).await;
        assert_eq!(says(&phone, room, "It's a new phone").await, "fine");
    }
}

/// Messages say for a while who was taken out. Somebody whose phone is off for longer hears it from what the user signed.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_takes_somebody_out_signs_it() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&eve, &eve_id)]).await;
    are_there(&[&alice, &bob], &room, 3).await;
    alice
        .run("rooms.remove", json!({ "room": room, "user": eve_id }))
        .await;
    let hand = ByHand::new(&server, &alice_id).await;
    let place = format!("rooms/{room}/state/io.github.orion2809.people/{alice_id}");
    let start = Instant::now();
    loop {
        let signed = hand.ask("GET", &place, Value::Null).await;
        let words: Value = serde_json::from_str(signed["words"].as_str().unwrap()).unwrap();
        let [came, went] = [0, 1].map(|at| words["people"][&eve_id][at].as_u64());
        if came.is_some() && came == went {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{words:#}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Mallory says again and again that Bob was let in once more. Alice's app, which let him in, would answer each time,
/// and nothing in the chat would show that Mallory looks whether it's there.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_finds_out_whether_an_app_is_there_by_counting() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), mallory) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        Anyone::new(&server)
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let invite = json!({ "room": room, "user": mallory.user });
    alice.run("rooms.invite", invite).await;
    mallory.join(&room).await;
    all_belong(&alice, &room).await;
    let id = matrix_sdk::ruma::RoomId::parse(&room).unwrap();
    let hers = mallory.client.get_room(&id).unwrap();
    let kind = matrix_sdk::ruma::events::StateEventType::from("io.github.orion2809.people");
    let says = async || -> Value {
        let content = hers.client().send(
            matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::Request::new(
                id.clone(),
                kind.clone(),
                alice_id.clone(),
            ),
        );
        let content: Value =
            serde_json::from_str(content.await.unwrap().into_content().json().get()).unwrap();
        serde_json::from_str(content["words"].as_str().unwrap()).unwrap()
    };
    let tell = async |words: Value| {
        let words = words.to_string();
        let encryption = mallory.client.encryption();
        let signature = encryption.sign_words(&id, &words).await.unwrap();
        let content = json!({ "words": words, "signature": signature });
        hers.send_state_event_raw("io.github.orion2809.people", &mallory.user, content)
            .await
            .unwrap();
    };
    let now = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        now.as_millis() as u64
    };
    let bob_there = says().await["people"][&bob_id].clone();
    let mut last = bob_there[0].as_u64().unwrap();
    // Without a name for his keys it wouldn't count.
    let bobs = bob_there[3].as_str().unwrap();
    let mut answers = 0;
    for _ in 0..6 {
        tell(json!({ "people": { &bob_id: [last + 1, 0, now(), bobs] } })).await;
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let now = says().await["people"][&bob_id][0].as_u64().unwrap();
            if now > last {
                (last, answers) = (now, answers + 1);
                break;
            }
        }
    }
    assert!((1..=3).contains(&answers), "{answers} answers");
    all_belong(&alice, &room).await;

    // As an admin she gives the group the name that it has, and then nobody but Alice says it.
    let admin = json!({ "room": room, "user": mallory.user, "admin": true });
    alice.run("rooms.set_role", admin).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = says().await["named"].clone();
    for _ in 0..2 {
        tell(json!({ "people": {}, "named": { "name": "Crew", "at": now() } })).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        tell(json!({ "people": {} })).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
    assert_eq!(says().await["named"], before);
}
