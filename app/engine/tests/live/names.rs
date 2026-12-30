//! A server that gives two people each other's names. Everything that one of them writes would seem to
//! come from the other.

use serde_json::{Value, json};

use super::{Device, chat, forger::Liar, group, register, server};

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
    let seen = alice.sees(&room, "The key is with me").await;
    assert_eq!(seen["sender"], bob_id);
    says(&carol, &room, "And with me").await;
    alice.sees(&room, "And with me").await;
    is_called(&alice, &room, &bob_id, "bob").await;
    is_called(&alice, &room, &carol_id, "carol").await;
    // Also above their messages, and in the list of chats.
    says(&bob, &room, "I have two").await;
    let seen = alice.sees(&room, "I have two").await;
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

    // A chat for two has the name of the person in it.
    let two = chat(&alice, &carol, &carol_id).await;
    says(&carol, &two, "Only us").await;
    alice.sees(&two, "Only us").await;
    alice
        .until("the chat's name", "rooms.list", json!({}), |list| {
            let rooms = list["rooms"].as_array().unwrap();
            rooms
                .iter()
                .any(|one| one["id"] == *two && one["name"] == "carol")
        })
        .await;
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
