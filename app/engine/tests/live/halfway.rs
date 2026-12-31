//! What is begun has to be finished, also if the server keeps its answer to itself.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{
    Between, ByHand, Device, PASSWORD, find, forger::Liar, group, people::code, register, server,
};

async fn signs_in(server: &str, user: &str, recovery: &str) -> Device {
    let device = Device::new().await;
    let sign_in = json!({ "server": server, "username": user, "password": PASSWORD });
    device.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    device.run("trust.unlock_recovery", unlock).await;
    device
}

/// The user removes the tablet. The server says that something is wrong with it, does nothing, and goes on
/// showing it.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_is_out_whatever_the_server_answers() {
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
    // The password isn't right. Nothing is begun then.
    let wrong = json!({ "device": id, "password": "not this one" });
    assert_eq!(
        code(&phone, "trust.remove_device", wrong).await,
        "wrong_password"
    );
    let room = group(&phone, &[]).await;
    let send = |text: &str| json!({ "room": room, "text": text });
    phone
        .run("timeline.send", send("Still for the tablet"))
        .await;
    tablet.sees(&room, "Still for the tablet").await;

    line.set(|request| {
        let removes = request.contains("/delete_devices");
        removes.then(|| (502, json!({})))
    });
    let remove = json!({ "device": id, "password": PASSWORD });
    let removed = phone.engine.dispatch("trust.remove_device", remove).await;
    assert!(removed.is_err());
    phone.run("timeline.send", send("Not for the tablet")).await;
    phone.sees(&room, "Not for the tablet").await;
    sleep(Duration::from_secs(3)).await;
    let items = tablet.run("timeline.open", json!({ "room": room })).await;
    let read = find(items["items"].as_array().unwrap(), "Not for the tablet");
    assert!(read.is_none(), "{read:?}");
}

/// Alice takes Mallory out. The server does it, but says that something went wrong, and hides from Bob that
/// Mallory is gone.
#[tokio::test(flavor = "multi_thread")]
async fn everybody_hears_who_was_taken_out_whatever_the_server_answers() {
    let Some(server) = server() else { return };
    let (line, to_bob) = (Between::new(&server).await, Liar::new(&server).await);
    let ((alice, _, _), (bob, bob_id, _), (mallory, mallory_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&to_bob.address, "bob"),
        register(&server, "mallory")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&mallory, &mallory_id)]).await;
    let send = |text: &str| json!({ "room": room, "text": text });
    bob.run("timeline.send", send("Hello")).await;
    mallory.sees(&room, "Hello").await;

    let hidden = mallory_id.clone();
    to_bob.tell(move |_, answer| hide_leave(answer, &hidden));
    line.lose_answers(|request| request.contains("/kick"));
    let remove = json!({ "room": room, "user": mallory_id });
    // It never hears whether the server did it.
    let removed = tokio::time::timeout(
        Duration::from_secs(50),
        alice.engine.dispatch("rooms.remove", remove),
    );
    let removed = removed.await;
    assert!(!matches!(removed, Ok(Ok(_))), "{removed:?}");
    alice.run("timeline.send", send("She is out")).await;
    bob.sees_whatever_is_missing(&room, "She is out").await;
    sleep(Duration::from_secs(2)).await;
    // Nothing that he writes from now on has a key that she has.
    let left = bob.run("rooms.strangers", json!({ "room": room })).await;
    assert_eq!(left["people"], json!([mallory_id]), "{left:#}");
    let said = code(&bob, "timeline.send", send("Not for Mallory")).await;
    assert_eq!(said, "not_let_in");

    // When the server says no, nothing has happened.
    line.lose_answers(|_| false);
    let no = json!({ "errcode": "M_FORBIDDEN", "error": "You can’t" });
    line.set(move |request| request.contains("/kick").then(|| (403, no.clone())));
    let remove = json!({ "room": room, "user": bob_id });
    let refused = code(&alice, "rooms.remove", remove).await;
    assert_eq!(refused, "forbidden");
    let strangers = alice.run("rooms.strangers", json!({ "room": room })).await;
    assert_eq!(strangers["people"], json!([]));
}

fn hide_leave(answer: &mut Value, user: &str) {
    match answer {
        Value::Array(all) => {
            all.retain(|one| {
                one["type"] != "m.room.member"
                    || one["state_key"] != *user
                    || one["content"]["membership"] != "leave"
            });
            for one in all {
                hide_leave(one, user);
            }
        }
        Value::Object(fields) => fields.values_mut().for_each(|one| hide_leave(one, user)),
        _ => (),
    }
}

/// Alice lets Eve in, and the server doesn't invite her. Weeks later it can't bring her in all the same.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_couldnt_be_invited_is_a_stranger_again() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (eve, eve_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "eve")
    );
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let no = json!({ "errcode": "M_FORBIDDEN", "error": "Not now" });
    line.set(move |request| {
        let invites = request.contains("/invite");
        invites.then(|| (403, no.clone()))
    });
    let invite = json!({ "room": room, "user": eve_id });
    assert_eq!(code(&alice, "rooms.invite", invite).await, "forbidden");
    sleep(Duration::from_secs(1)).await;

    let forged = ByHand::new(&server, &alice_id).await;
    let place = format!("rooms/{room}/invite");
    forged
        .ask("POST", &place, json!({ "user_id": eve_id }))
        .await;
    eve.until("the invite", "rooms.list", json!({}), |list| {
        let all = list["rooms"].as_array().unwrap();
        all.iter().any(|one| one["id"] == *room)
    })
    .await;
    eve.run("rooms.accept", json!({ "room": room })).await;
    for one in [&alice, &bob] {
        one.until(
            "a stranger",
            "rooms.strangers",
            json!({ "room": room }),
            |said| said["people"] == json!([eve_id]),
        )
        .await;
    }
}

/// Without a connection nobody hears that the choice changed. Once it's back, they do.
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_about_receipts_gets_to_the_other_devices_later() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let tablet = signs_in(&server, &alice_id, &recovery).await;
    sleep(Duration::from_secs(3)).await;
    line.set(|request| {
        let tells = request.contains("/sendToDevice/");
        tells.then(|| (502, json!({})))
    });
    let off = json!({ "on": false });
    let _ = phone.engine.dispatch("account.set_receipts", off).await;
    line.set(|_| None);
    // It looks again when there's news of a device of its own.
    let _another = signs_in(&server, &alice_id, &recovery).await;
    tablet
        .until("the choice", "account.receipts", json!({}), |answer| {
            answer["on"] == false
        })
        .await;
}
