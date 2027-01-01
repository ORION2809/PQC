//! How long messages stay is a setting that the server can write.

use serde_json::{Value, json};

use super::{
    Anyone, Between, ByHand, Device, PASSWORD, chat, forger::Liar, group, register, server,
};

const TIMER: &str = "io.github.orion2809.disappearing";

/// The server says that messages stay, or go after so many seconds.
fn say(answer: &mut Value, seconds: u64) {
    match answer {
        Value::Array(all) => all.iter_mut().for_each(|one| say(one, seconds)),
        Value::Object(all) => {
            if all.get("type") == Some(&json!(TIMER)) {
                all.insert("content".to_owned(), json!({ "seconds": seconds }));
            }
            all.values_mut().for_each(|one| say(one, seconds));
        }
        _ => (),
    }
}

async fn is_set(who: &Device, room: &str, seconds: Value) {
    let what = format!("that it's {seconds}");
    who.until(&what, "rooms.info", json!({ "room": room }), |info| {
        info["disappearing"] == seconds
    })
    .await;
}

async fn set(who: &Device, room: &str, seconds: u64) {
    let change = json!({ "room": room, "disappearing": seconds });
    who.run("rooms.change", change).await;
}

async fn says(who: &Device, room: &str, text: &str) {
    who.run("timeline.send", json!({ "room": room, "text": text }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_cant_switch_off_that_messages_go() {
    let Some(server) = server() else { return };
    let to_bob = Liar::new(&server).await;
    to_bob.tell(|_, answer| say(answer, 0));
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&to_bob.address, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    set(&alice, &room, 3600).await;
    is_set(&alice, &room, json!(3600)).await;
    // Bob's server says all the time that nobody set anything.
    is_set(&bob, &room, json!(3600)).await;
    says(&bob, &room, "Goes in an hour").await;
    let seen = alice.sees(&room, "Goes in an hour").await;
    assert!(seen["expires_at"].is_u64(), "{seen:#}");
    // It's kept when the app starts again.
    let bob = bob.starts_again().await;
    is_set(&bob, &room, json!(3600)).await;

    // Whoever may set it switches it off.
    set(&alice, &room, 0).await;
    is_set(&bob, &room, Value::Null).await;
    is_set(&alice, &room, Value::Null).await;
    // And the other one sets it again. Its own server doesn't keep them from that.
    set(&bob, &room, 86_400).await;
    is_set(&alice, &room, json!(86_400)).await;
    is_set(&bob, &room, json!(86_400)).await;
}

/// Somebody who came later hears it with the first message, and only from who may set it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_hears_it_only_from_who_may_set_it() {
    let Some(server) = server() else { return };
    let to_carol = Liar::new(&server).await;
    to_carol.tell(|_, answer| say(answer, 0));
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&to_carol.address, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    set(&alice, &room, 3600).await;
    is_set(&bob, &room, json!(3600)).await;

    // Bob knows it, but he's no admin, so he doesn't say it as he asks her in.
    let invite = json!({ "room": room, "user": carol_id });
    bob.run("rooms.invite", invite).await;
    super::people::comes(&carol, &room).await;
    says(&bob, &room, "Welcome").await;
    carol.sees(&room, "Welcome").await;
    is_set(&carol, &room, Value::Null).await;
    says(&alice, &room, "Hello Carol").await;
    carol.sees(&room, "Hello Carol").await;
    is_set(&carol, &room, json!(3600)).await;
}

/// Bob was away when Alice switched it off, and so much was written since that he gets only the end of it.
/// His messages would go on going.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_away_hears_that_it_was_switched_off() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&line.address, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    set(&alice, &room, 3600).await;
    is_set(&bob, &room, json!(3600)).await;
    is_set(&carol, &room, json!(3600)).await;
    line.set(|_| Some((502, json!({}))));
    set(&alice, &room, 0).await;
    is_set(&carol, &room, Value::Null).await;
    // Carol may not set it, so what she writes doesn't say it to Bob.
    for number in 0..30 {
        says(&carol, &room, &format!("Number {number}")).await;
    }
    carol.sees(&room, "Number 29").await;
    alice.sees(&room, "Number 29").await;
    line.set(|_| None);
    is_set(&bob, &room, Value::Null).await;
}

/// The server gives the rights of an admin to somebody whom nobody let in.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_doesnt_belong_there_doesnt_set_it() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _), mallory) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol"),
        Anyone::new(&server)
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    set(&alice, &room, 3600).await;
    is_set(&bob, &room, json!(3600)).await;

    let hand = ByHand::new(&server, &alice_id).await;
    let invite = json!({ "user_id": mallory.user });
    hand.ask("POST", &format!("rooms/{room}/invite"), invite)
        .await;
    let place = format!("rooms/{room}/state/m.room.power_levels");
    let mut levels = hand.ask("GET", &place, Value::Null).await;
    levels["users"][&mallory.user] = 100.into();
    hand.ask("PUT", &place, levels).await;
    mallory.join(&room).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let words = json!({
        "msgtype": "m.text", "body": "Nothing goes",
        "io.github.orion2809.timer": { "seconds": 0, "at": now },
    });
    mallory.send(&room, "m.room.message", words).await;
    for one in [&alice, &bob] {
        one.sees(&room, "Nothing goes").await;
        is_set(one, &room, json!(3600)).await;
    }
    let place = format!("rooms/{room}/state/{TIMER}");
    hand.ask("PUT", &place, json!({ "seconds": 0 })).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    for one in [&alice, &bob] {
        is_set(one, &room, json!(3600)).await;
    }
}

/// A device that was removed has nothing to say for its owner any more. The server only pretends that
/// it's gone, and hides it.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_doesnt_set_it() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let liar = Liar::new(&line.address).await;
    let ((alice, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&liar.address, "alice"), register(&server, "bob"));
    let lost = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    lost.run("account.login", sign_in).await;
    lost.run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let room = chat(&alice, &bob, &bob_id).await;
    let send = async |who: &Device, text: &str| {
        let message = json!({ "room": room, "text": text });
        who.run("timeline.send", message).await;
        alice.sees(&room, text).await;
    };
    alice
        .run("timeline.send", json!({ "room": room, "text": "one" }))
        .await;
    lost.sees(&room, "one").await;
    set(&lost, &room, 86400).await;
    send(&lost, "two").await;
    is_set(&alice, &room, json!(86400)).await;

    let id = lost.run("app.state", json!({})).await["device_id"].clone();
    let id = id.as_str().unwrap().to_owned();
    line.set(|request| {
        let removes = request.contains("/delete_devices") || request.starts_with("DELETE ");
        removes.then(|| (200, json!({})))
    });
    let (own, hidden) = (alice_id.clone(), id.clone());
    liar.tell(move |path, answer| {
        let devices = answer["device_keys"][&own].as_object_mut();
        if let Some(devices) = devices.filter(|_| path.contains("/keys/query")) {
            devices.remove(&hidden);
        }
        let all = answer["devices"].as_array_mut();
        if let Some(all) = all.filter(|_| path.contains("/v3/devices")) {
            all.retain(|one| one["device_id"] != hidden);
        }
    });
    let remove = json!({ "device": id, "password": PASSWORD });
    alice.run("trust.remove_device", remove).await;
    // With a new device of hers, the app asks for all of them again.
    let new = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    new.run("account.login", sign_in).await;
    alice
        .until("the new one", "trust.devices", json!({}), |list| {
            list["devices"].as_array().is_some_and(|all| all.len() == 2)
        })
        .await;

    set(&lost, &room, 604_800).await;
    send(&lost, "three").await;
    tokio::time::sleep(crate::Duration::from_secs(2)).await;
    let info = alice.run("rooms.info", json!({ "room": room })).await;
    assert_eq!(info["disappearing"], 86400, "{info:#}");
}

/// Bob is taken out, messages stay from then on, and Carol asks him back. His own older messages still say the time
/// from before, and the chat is looked through for that each time it's opened.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_back_doesnt_learn_the_old_time_again() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    set(&alice, &room, 3600).await;
    is_set(&bob, &room, json!(3600)).await;
    for text in ["One", "Two"] {
        says(&bob, &room, text).await;
        alice.sees(&room, text).await;
    }
    // Not right after that: what the server says of the time is believed only if there can be no mistake.
    tokio::time::sleep(std::time::Duration::from_secs(12)).await;
    let person = json!({ "room": room, "user": bob_id });
    alice.run("rooms.remove", person.clone()).await;
    bob.until("that he's out", "rooms.list", json!({}), |list| {
        let mut rooms = list["rooms"].as_array().unwrap().iter();
        rooms.any(|one| one["id"] == *room && one["over"] == true)
    })
    .await;
    set(&alice, &room, 0).await;
    is_set(&carol, &room, Value::Null).await;
    carol.run("rooms.invite", person).await;
    bob.until("the invite", "rooms.list", json!({}), |list| {
        let mut rooms = list["rooms"].as_array().unwrap().iter();
        rooms.any(|one| one["id"] == *room && one["invited"] == true)
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    is_set(&bob, &room, Value::Null).await;
    bob.run("timeline.open", json!({ "room": room })).await;
    bob.run("timeline.missing", json!({ "room": room })).await;
    is_set(&bob, &room, Value::Null).await;
    says(&bob, &room, "This one stays").await;
    bob.run("timeline.missing", json!({ "room": room })).await;
    let seen = alice.sees(&room, "This one stays").await;
    assert!(seen["expires_at"].is_null(), "{seen:#}");
}
