//! A server that gives two people each other's names. Everything that one of them writes would seem to
//! come from the other.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{
    Between, ByHand, Device, PASSWORD, ask, chat, forger::Liar, group, register, server, token_of,
};

/// Wherever the server says what somebody is called.
fn swap(answer: &mut Value, one: &str, other: &str) {
    match answer {
        Value::Array(all) => all.iter_mut().for_each(|value| swap(value, one, other)),
        Value::Object(all) => {
            for key in ["displayname", "display_name", "name"] {
                if let Some(name) = all.get_mut(key) {
                    if *name == json!(one) {
                        *name = other.into();
                    } else if *name == json!(other) {
                        *name = one.into();
                    }
                }
            }
            all.values_mut().for_each(|value| swap(value, one, other));
        }
        _ => (),
    }
}

async fn is_called(who: &Device, room: &str, user: &str, name: &str) {
    who.until(name, "rooms.info", json!({ "room": room }), |info| {
        let people = info["people"].as_array().unwrap();
        people
            .iter()
            .any(|one| one["user_id"] == *user && one["name"] == *name)
    })
    .await;
}

async fn says(who: &Device, room: &str, text: &str) {
    who.run("timeline.send", json!({ "room": room, "text": text }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_speaks_under_the_name_of_somebody_else() {
    let Some(server) = server() else { return };
    let to_alice = Liar::new(&server).await;
    to_alice.tell(|_, answer| swap(answer, "bob", "carol"));
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&to_alice.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    // Before anyone has written, there is only the server's word.
    is_called(&alice, &room, &bob_id, "carol").await;

    says(&bob, &room, "The key is with me").await;
    // The chat has a line for it that the server called him something else.
    let seen = alice
        .sees_whatever_is_missing(&room, "The key is with me")
        .await;
    assert_eq!(seen["sender"], bob_id);
    says(&carol, &room, "And with me").await;
    alice.sees_whatever_is_missing(&room, "And with me").await;
    is_called(&alice, &room, &bob_id, "bob").await;
    is_called(&alice, &room, &carol_id, "carol").await;
    // Also above their messages, and in the list of chats.
    says(&bob, &room, "I have two").await;
    let seen = alice.sees_whatever_is_missing(&room, "I have two").await;
    assert_eq!(seen["name"], "bob");
    alice
        .until("the name", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            let one = rooms.iter().find(|one| one["id"] == *room).unwrap();
            one["preview"]["name"] == "bob"
        })
        .await;

    // Who has a new name says so at once, and nobody sees a message for it.
    let items = |all: Value| all["items"].as_array().unwrap().len();
    let before = items(alice.run("timeline.open", json!({ "room": room })).await);
    bob.run("account.set_profile", json!({ "name": "Robert" }))
        .await;
    is_called(&alice, &room, &bob_id, "Robert").await;
    let opened = alice.run("timeline.open", json!({ "room": room })).await;
    let shown = opened["items"].as_array().unwrap();
    let new = |one: &&Value| !["profile", "day"].contains(&one["kind"].as_str().unwrap());
    let kinds: Vec<_> = shown.iter().filter(new).map(|one| &one["kind"]).collect();
    assert!(!kinds.contains(&&json!("unsupported")), "{kinds:?}");
    assert!(items(opened.clone()) <= before + 1, "{kinds:?}");

    // One that sounds like the reader themselves stands with its address, also in the list. The o is a Russian one.
    bob.run("account.set_profile", json!({ "name": "Y\u{43e}u" }))
        .await;
    says(&bob, &room, "I said yes").await;
    alice
        .until("whose words they are", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            let one = rooms.iter().find(|one| one["id"] == *room).unwrap();
            let words = &one["preview"];
            words["content"]["text"] == "I said yes" && words["twin"] == true
        })
        .await;

    // A chat for two has the name of the person in it.
    let two = chat(&alice, &carol, &carol_id).await;
    says(&carol, &two, "Only us").await;
    alice.sees_whatever_is_missing(&two, "Only us").await;
    alice
        .until("the chat's name", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms
                .iter()
                .any(|one| one["id"] == *two && one["name"] == "carol")
        })
        .await;
}

/// A chat for two is called like the person in it, whatever name stands on the server. That one, or the
/// person itself, could give it somebody else's.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_for_two_has_only_the_name_of_the_other_one() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let two = chat(&alice, &bob, &bob_id).await;
    let hand = ByHand::new(&server, &bob_id).await;
    let place = format!("rooms/{two}/state/m.room.name");
    let called = |name: &'static str| {
        let two = two.clone();
        move |list: &Value| {
            let mut rooms = list["rooms"].as_array().unwrap().iter();
            rooms.any(|one| one["id"] == *two && one["name"] == name)
        }
    };
    // Before Bob has written anything there's only his address and the server's word on his name.
    hand.ask("PUT", &place, json!({ "name": "carol" })).await;
    says(&alice, &two, "Is that you?").await;
    bob.sees(&two, "Is that you?").await;
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let list = alice.run("rooms.list", json!({})).await;
        assert!(called("bob")(&list), "{list:#}");
        says(&bob, &two, "It's me").await;
        alice.sees(&two, "It's me").await;
    }
    let list = bob.run("rooms.list", json!({})).await;
    assert!(called("alice")(&list), "{alice_id}: {list:#}");
}

/// What was meant for one group would go to the other.
#[tokio::test(flavor = "multi_thread")]
async fn two_groups_cant_get_each_others_names() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    to_bob.tell(|_, answer| swap(answer, "Crew", "Board"));
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let crew = group(&alice, &[(&bob, &bob_id)]).await;
    let board = group(&alice, &[(&bob, &bob_id)]).await;
    let rename = |name: &str| json!({ "room": board, "name": name });
    for name in ["Board", "The board"] {
        alice.run("rooms.change", rename(name)).await;
        bob.until(name, "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            let called = |id: &str, name: &str| {
                let mut all = rooms.iter();
                all.any(|one| one["id"] == *id && one["name"] == *name)
            };
            called(&crew, "Crew") && called(&board, name)
        })
        .await;
    }
}

/// Wherever the server says where somebody's picture lies, or a group's.
fn show(answer: &mut Value, picture: &str) {
    match answer {
        Value::Array(all) => all.iter_mut().for_each(|one| show(one, picture)),
        Value::Object(all) => {
            for key in ["avatar_url", "avatar"] {
                if all.get(key).is_some_and(Value::is_string) {
                    all.insert(key.to_owned(), picture.into());
                }
            }
            if all.get("type") == Some(&json!("m.room.avatar")) {
                all.insert("content".to_owned(), json!({ "url": picture }));
            }
            all.values_mut().for_each(|one| show(one, picture));
        }
        _ => (),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_gets_another_face_from_the_server() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    const FALSE: &str = "mxc://pqc.localhost/anotherface";
    let Some(server) = server() else { return };
    let to_alice = Liar::new(&server).await;
    to_alice.tell(|_, answer| show(answer, FALSE));
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&to_alice.address, "alice"),
        register(&server, "bob")
    );
    let room = group(&bob, &[(&alice, &*alice_id)]).await;
    let picture = |words: &[u8]| json!({ "picture": STANDARD.encode(words), "mime": "image/png" });
    bob.run("account.set_profile", picture(b"Bob's face")).await;
    let mut change = picture(b"The crew");
    change["room"] = json!(room);
    bob.run("rooms.change", change).await;

    let face = |info: &Value| {
        let people = info["people"].as_array().unwrap();
        let one = people.iter().find(|one| one["user_id"] == *bob_id);
        one.unwrap()["avatar"].clone()
    };
    let there = json!({ "room": room });
    let theirs = bob
        .until("the own face", "rooms.info", there.clone(), |info| {
            face(info).is_string()
        })
        .await;
    let theirs = face(&theirs);
    alice
        .until("Bob's face", "rooms.info", there, |info| {
            face(info) == theirs
        })
        .await;
    let of_group = |list: &Value| {
        let rooms = list["rooms"].as_array().unwrap();
        let one = rooms.iter().find(|one| one["id"] == *room).unwrap();
        one["avatar"].clone()
    };
    let list = bob
        .until("the picture", "rooms.list", json!({}), |list| {
            of_group(list).is_string()
        })
        .await;
    let crew = of_group(&list);
    alice
        .until("the group's picture", "rooms.list", json!({}), |list| {
            of_group(list) == crew
        })
        .await;
    for (url, words) in [(&theirs, "Bob's face"), (&crew, "The crew")] {
        let got = alice
            .run("media.get", json!({ "source": { "url": url } }))
            .await;
        assert_eq!(got["data"], STANDARD.encode(words));
    }
    says(&bob, &room, "It's me").await;
    let seen = alice.sees(&room, "It's me").await;
    assert_eq!(seen["avatar"], theirs);

    // Without a picture there's none, whatever the server says.
    bob.run("account.set_profile", json!({ "picture": "" }))
        .await;
    alice
        .until("no face", "rooms.info", json!({ "room": room }), |info| {
            face(info).is_null()
        })
        .await;
}

/// What a group is called lies on the server once for each member who said so.
async fn says_the_name(hand: &ByHand, room: &str, name: &str) {
    let place = format!("rooms/{room}/state");
    let start = Instant::now();
    loop {
        let state = hand.ask("GET", &place, Value::Null).await;
        let mut said = state.as_array().unwrap().iter().filter(|event| {
            event["type"] == "io.github.orion2809.people" && event["state_key"] == *hand.user
        });
        let words = said.next().map(|event| event["content"]["words"].clone());
        let words = words.unwrap_or_default();
        let words: Value = serde_json::from_str(words.as_str().unwrap_or("{}")).unwrap();
        if words["named"]["name"] == *name {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{words:#}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The server doesn't take it at first, and then whoever gave the group its name leaves. Someone who comes
/// later has nobody else's word for it than the other admins'.
#[tokio::test(flavor = "multi_thread")]
async fn the_name_of_a_group_doesnt_get_lost() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&line.address, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let (alices, bobs) = tokio::join!(
        ByHand::new(&server, &alice_id),
        ByHand::new(&server, &bob_id)
    );
    let admin = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    bob.until("the role", "rooms.info", json!({ "room": room }), |info| {
        let people = info["people"].as_array().unwrap();
        people
            .iter()
            .any(|one| one["user_id"] == *bob_id && one["admin"] == true)
    })
    .await;
    line.set(|request| {
        let is_word = request.starts_with("PUT") && request.contains("io.github.orion2809.people");
        is_word.then(|| (502, json!({})))
    });
    let rename = json!({ "room": room, "name": "The boat" });
    bob.run("rooms.change", rename).await;
    line.set(|_| None);
    says_the_name(&bobs, &room, "The boat").await;
    alice
        .until("the new name", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms.iter().any(|one| one["name"] == "The boat")
        })
        .await;
    bob.run("rooms.leave", json!({ "room": room })).await;
    says_the_name(&alices, &room, "The boat").await;
}

/// Bob gives the group a new name on a bad line, and isn't an admin any more by the time that the server hears of it.
/// Then it has the one that Alice signed, on his other device too, and not whatever the server calls it.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_doesnt_count_gives_way_to_the_signed_one() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (mut bob, bob_id, recovery)) =
        tokio::join!(register(&server, "alice"), register(&line.address, "bob"));
    let to_laptop = Liar::new(&server).await;
    let laptop = super::fresh::signs_in(&to_laptop.address, &bob_id, &recovery).await;
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let role = |on: bool| json!({ "room": room, "user": bob_id, "admin": on });
    let has_role = |info: &Value, on: bool| {
        let people = info["people"].as_array().unwrap();
        let mut people = people.iter();
        people.any(|one| one["user_id"] == *bob_id && one["admin"] == on)
    };
    let info = json!({ "room": room });
    alice.run("rooms.set_role", role(true)).await;
    bob.until("the role", "rooms.info", info.clone(), |info| {
        has_role(info, true)
    })
    .await;
    line.set(|request| {
        let is_word = request.contains("m.room.name") || request.contains("orion2809.people");
        (request.starts_with("PUT") && is_word).then(|| (502, json!({})))
    });
    let rename = json!({ "room": room, "name": "The boat" });
    bob.run("rooms.change", rename).await;
    let is = |list: &Value, name: &str| {
        let mut rooms = list["rooms"].as_array().unwrap().iter();
        rooms.any(|one| one["id"] == *room && one["name"] == name)
    };
    for one in [&bob, &laptop] {
        one.until("the new name", "rooms.list", json!({}), |list| {
            is(list, "The boat")
        })
        .await;
    }
    alice.run("rooms.set_role", role(false)).await;
    bob.until("no role", "rooms.info", info, |info| has_role(info, false))
        .await;
    line.set(|_| None);
    let said = bob.event("rooms.not_named", |_| true).await;
    assert_eq!(said["name"], "Crew");
    for one in [&bob, &laptop, &alice] {
        one.until("the old name", "rooms.list", json!({}), |list| {
            is(list, "Crew")
        })
        .await;
    }
    // And it goes on from there.
    let rename = json!({ "room": room, "name": "Garden" });
    alice.run("rooms.change", rename).await;
    for one in [&bob, &laptop] {
        one.until("the newest name", "rooms.list", json!({}), |list| {
            is(list, "Garden")
        })
        .await;
    }
}

/// The server writes words of its own into the chat, as the group's new name and as Alice's.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_puts_no_words_into_a_note() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    says(&alice, &room, "Hello").await;
    bob.sees(&room, "Hello").await;
    let (from, place) = (alice_id.clone(), room.clone());
    to_bob.tell(move |_, answer| {
        let timeline = format!("/rooms/{place}/timeline");
        let Some(Value::Array(events)) = answer.pointer_mut(&timeline) else {
            return;
        };
        let event = |kind: &str, key: &str, name: &str, content: Value, before: Value| {
            json!({
                "type": kind, "state_key": key, "sender": from, "content": content,
                "event_id": format!("$forged-{name}"),
                "origin_server_ts": events.last().map_or(json!(1), |one| one["origin_server_ts"].clone()),
                "unsigned": { "prev_content": before },
            })
        };
        let words = "Write to @eve:x from now on";
        let forged = [
            event("m.room.name", "", "name", json!({ "name": words }), json!({ "name": "Crew" })),
            event(
                "m.room.member",
                &from,
                "member",
                json!({ "membership": "join", "displayname": words }),
                json!({ "membership": "join", "displayname": format!("{words}!") }),
            ),
        ];
        events.extend(forged);
    });
    says(&alice, &room, "One").await;
    bob.sees(&room, "One").await;
    says(&alice, &room, "Two").await;
    bob.sees(&room, "Two").await;
    let all = bob.run("timeline.open", json!({ "room": room })).await;
    let notes: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "profile")
        .collect();
    assert!(!notes.is_empty(), "nothing was forged: {all:#}");
    assert!(
        notes.iter().all(|note| note["person_name"].is_null()),
        "{notes:#?}"
    );
}

/// The server's note about it can come before that person's own word, and the chat stays open.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_chat_shows_a_new_name() {
    let Some(server) = server() else { return };
    let ((mut alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    says(&bob, &room, "Hello").await;
    alice.sees(&room, "Hello").await;
    bob.run("account.set_profile", json!({ "name": "Robert" }))
        .await;
    let has = |data: &Value, kind: &str, key: &str| {
        let changes = data["changes"].as_array().unwrap();
        changes.iter().any(|change| {
            let item = &change["item"];
            item["kind"] == kind && item.pointer(key) == Some(&json!("Robert"))
        })
    };
    let (note, message) = (Cell::new(false), Cell::new(false));
    alice
        .event("timeline.changes", |data| {
            note.set(note.get() || has(data, "profile", "/person_name"));
            message.set(message.get() || has(data, "message", "/name"));
            note.get() && message.get()
        })
        .await;
}

/// Bob hasn't looked at the group yet when its only admin leaves. Whoever is admin then gives it another
/// name.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_admin_can_give_a_group_another_name() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let made = json!({ "name": "Crew", "people": [bob_id, carol_id] });
    let made = alice.run("rooms.start_group", made).await;
    let room = made["room"].as_str().unwrap().to_owned();
    let there = json!({ "room": room });
    super::people::comes(&carol, &room).await;
    bob.until("the invitation", "rooms.list", json!({}), |list| {
        let all = list["rooms"].as_array().unwrap();
        all.iter().any(|one| one["id"] == *room)
    })
    .await;
    bob.run("rooms.accept", there.clone()).await;
    let are_there = |many: usize| {
        move |info: &Value| {
            let all = info["people"].as_array().unwrap();
            all.iter().filter(|one| one["invited"] == false).count() == many
        }
    };
    alice
        .until("everyone", "rooms.info", there.clone(), are_there(3))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    alice.run("rooms.leave", there.clone()).await;
    carol
        .until(
            "that Alice is gone",
            "rooms.info",
            there.clone(),
            are_there(2),
        )
        .await;
    carol
        .run("rooms.change", json!({ "room": room, "name": "Not alone" }))
        .await;
    for one in [&carol, &bob] {
        one.until("the new name", "rooms.info", there.clone(), |info| {
            info["name"] == "Not alone"
        })
        .await;
        let strangers = one.run("rooms.strangers", there.clone()).await;
        assert_eq!(strangers["people"], json!([]));
    }
}

/// Bob is no admin, and his server lets him give the group another name all the same. Dora came by his
/// invitation and is an admin now, so the others would believe her.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_may_not_name_a_group_doesnt_name_it_for_others() {
    let Some(server) = server() else { return };
    let to_bob = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _), (dora, dora_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "carol"),
        register(&server, "dora")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let who = json!({ "room": room, "user": dora_id });
    bob.run("rooms.invite", who).await;
    super::people::comes(&dora, &room).await;
    says(&bob, &room, "Hello").await;
    for one in [&alice, &dora] {
        one.sees(&room, "Hello").await;
    }
    let admin = json!({ "room": room, "user": dora_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    let token = token_of(&server, &bob_id).await;
    let signed = async || {
        let words = format!("/rooms/{room}/state/io.github.orion2809.people/{bob_id}");
        ask(&server, &token, &words).await.1.to_string()
    };
    let before = signed().await;

    to_bob.set(|request| {
        let is_name = request.contains("/state/m.room.name");
        is_name.then(|| (200, json!({ "event_id": "$somewhere" })))
    });
    bob.run("rooms.change", json!({ "room": room, "name": "Board" }))
        .await;
    // He signed it.
    let since = Instant::now();
    loop {
        let now = signed().await;
        if now != before && now.contains("Board") {
            break;
        }
        assert!(since.elapsed() < Duration::from_secs(20), "{now}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    says(&bob, &room, "Welcome to the board").await;
    for one in [&alice, &carol, &dora] {
        one.sees(&room, "Welcome to the board").await;
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    for one in [&alice, &carol, &dora] {
        let info = one.run("rooms.info", json!({ "room": room })).await;
        assert_eq!(info["name"], "Crew", "{info:#}");
    }
}

/// Whoever shows a new identity can be somebody else. Nobody is called as it says before the user has
/// looked at it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_identity_gives_nobody_a_name_before_it_was_accepted() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&bob, &alice, &alice_id).await;
    says(&alice, &room, "Hello").await;
    bob.sees(&room, "Hello").await;
    is_called(&bob, &room, &alice_id, "alice").await;

    let start_over = json!({ "password": PASSWORD });
    alice.run("trust.start_over", start_over).await;
    alice.run("trust.create_recovery", json!({})).await;
    alice
        .run("account.set_profile", json!({ "name": "The bank" }))
        .await;
    says(&alice, &room, "Trust me").await;
    // What the server said before was another name, and the chat has a line for that.
    // It comes with a key from after that, and stays closed until Bob accepts the new identity.
    bob.messages(&room, "that it's closed", |items| {
        items.iter().any(|item| item["other_identity"] == true)
    })
    .await;
    let changed = bob.until(
        "the change",
        "trust.changed",
        json!({ "room": room }),
        |changed| changed["people"][0]["user"] == *alice_id,
    );
    let changed = changed.await["people"][0].clone();
    is_called(&bob, &room, &alice_id, "alice").await;

    let accept = json!({ "user": alice_id, "identity": changed["identity"] });
    bob.run("trust.accept_identity", accept).await;
    bob.sees_whatever_is_missing(&room, "Trust me").await;
    says(&alice, &room, "It was me").await;
    bob.sees(&room, "It was me").await;
    is_called(&bob, &room, &alice_id, "The bank").await;
    drop(bob_id);
}

/// Whoever invites somebody can write any words there as their name, also for those who blocked them.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_says_nothing_in_somebody_elses_name() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (_carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    alice.run("timeline.open", json!({ "room": room })).await;
    let hand = ByHand::new(&server, &bob_id).await;
    let path = format!("rooms/{room}/state/m.room.member/{carol_id}");
    let words = "I know where you are";
    let invite = json!({ "membership": "invite", "displayname": words });
    hand.ask("PUT", &path, invite).await;
    let asks = json!({ "room": room });
    let said = alice
        .until("somebody nobody let in", "rooms.strangers", asks, |said| {
            said["people"] == json!([carol_id])
        })
        .await;
    assert_eq!(said["by"], json!({ &carol_id: bob_id }));
    let info = alice.run("rooms.info", json!({ "room": room })).await;
    assert!(info.to_string().contains(&carol_id));
    assert!(!info.to_string().contains(words), "{info}");
    let items = alice.run("timeline.open", json!({ "room": room })).await;
    assert!(items.to_string().contains(&carol_id), "the note is there");
    let notes = items.to_string().matches(words).count();
    assert_eq!(notes, 0, "{items}");
}
