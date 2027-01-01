//! What is begun has to be finished, also if the server keeps its answer to itself.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{
    Between, ByHand, Device, PASSWORD, chat, find, forger::Liar, group, people::code, register,
    server,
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
    // The tablet knows the key of the backup, and the page on protection says so.
    let state = phone.run("app.state", json!({})).await;
    assert_eq!(state["protection"]["backup"], true);
    assert_eq!(state["protection"]["backup_shared"], true);
    line.set(|_| None);
    let password = json!({ "password": PASSWORD });
    phone.run("account.prove", password).await;
    let made = phone.run("trust.create_recovery", json!({})).await;
    let kept = json!({ "recovery_key": made["recovery_key"] });
    let state = phone.run("trust.recovery_kept", kept).await;
    assert_eq!(state["protection"]["backup_shared"], false);
}

/// The line breaks while the user removes the tablet, and then the app is closed. The tablet still gets what
/// others write, so the next start says at once that it isn't removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_was_cut_short_is_said_at_the_next_start() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let tablet = signs_in(&server, &alice_id, &recovery).await;
    let id = tablet.run("app.state", json!({})).await["device_id"].clone();
    let two = |list: &Value| list["devices"].as_array().unwrap().len() == 2;
    phone
        .until("the tablet", "trust.devices", json!({}), two)
        .await;
    let passcode = json!({ "passcode": "2718281" });
    phone.run("app.set_passcode", passcode.clone()).await;
    let password = json!({ "old": "not this", "new": "Another one 7", "sign_out_others": true });
    let refused = code(&phone, "account.change_password", password).await;
    assert_eq!(refused, "wrong_password");
    line.set(|request| {
        let removes = request.contains("/delete_devices");
        removes.then(|| (502, json!({})))
    });
    let remove = json!({ "device": id, "password": PASSWORD });
    let removed = phone.engine.dispatch("trust.remove_device", remove.clone());
    assert!(removed.await.is_err());

    phone.run("app.lock", json!({})).await;
    let state = phone.run("app.unlock", passcode.clone()).await;
    assert_eq!(state["password_waits"], false);
    let state = phone
        .until("the question", "app.state", json!({}), |state| {
            state["new_devices"][0]["cut"] == true
        })
        .await;
    assert_eq!(state["new_devices"][0]["id"], id);

    // The same when the password is being changed.
    let password = json!({ "old": PASSWORD, "new": "Another one 7", "sign_out_others": true });
    let changed = phone.engine.dispatch("account.change_password", password);
    assert!(changed.await.is_err());
    phone.run("app.lock", json!({})).await;
    let state = phone.run("app.unlock", passcode).await;
    assert_eq!(state["password_waits"], true);
    phone.run("account.leave_password", json!({})).await;

    line.set(|_| None);
    phone.run("trust.remove_device", remove).await;
    let state = phone
        .until("no question", "app.state", json!({}), |state| {
            state["new_devices"] == json!([])
        })
        .await;
    assert_eq!(state["password_waits"], false);
}

/// Alice takes Mallory out, the line breaks, and the app is closed.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_being_taken_out_is_out_after_the_next_start() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (mallory, mallory_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "mallory")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&mallory, &mallory_id)]).await;
    let passcode = json!({ "passcode": "2718281" });
    alice.run("app.set_passcode", passcode.clone()).await;
    line.set(|request| request.contains("/kick").then(|| (502, json!({}))));
    let remove = json!({ "room": room, "user": mallory_id });
    let removed = alice.engine.dispatch("rooms.remove", remove).await;
    assert!(removed.is_err());
    alice.run("app.lock", json!({})).await;
    line.set(|_| None);
    alice.run("app.unlock", passcode).await;
    bob.until(
        "two people",
        "rooms.info",
        json!({ "room": room }),
        |info| info["people"].as_array().unwrap().len() == 2,
    )
    .await;
    alice.run("timeline.open", json!({ "room": room })).await;
    let send = json!({ "room": room, "text": "Without her" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "Without her").await;

    // Again, and this time only the answer is lost. Bob lets her in once more before Alice is back.
    let admin = json!({ "room": room, "user": bob_id, "admin": true });
    alice.run("rooms.set_role", admin).await;
    let invite = json!({ "room": room, "user": mallory_id });
    alice.run("rooms.invite", invite.clone()).await;
    comes(&mallory, &room).await;
    are_there(&bob, &room, 3).await;
    are_there(&alice, &room, 3).await;
    line.lose_answers(|request| request.contains("/kick"));
    let remove = json!({ "room": room, "user": mallory_id });
    let removed = alice.engine.dispatch("rooms.remove", remove);
    let _ = tokio::time::timeout(Duration::from_secs(3), removed).await;
    alice.run("app.lock", json!({})).await;
    are_there(&bob, &room, 2).await;
    sleep(Duration::from_secs(2)).await;
    bob.run("rooms.invite", invite).await;
    comes(&mallory, &room).await;
    are_there(&bob, &room, 3).await;
    line.lose_answers(|_| false);
    alice
        .run("app.unlock", json!({ "passcode": "2718281" }))
        .await;
    sleep(Duration::from_secs(6)).await;
    are_there(&bob, &room, 3).await;
    are_there(&alice, &room, 3).await;
}

async fn are_there(one: &Device, room: &str, many: usize) {
    one.until("so many", "rooms.info", json!({ "room": room }), |info| {
        info["people"].as_array().unwrap().len() == many
    })
    .await;
}

async fn comes(one: &Device, room: &str) {
    one.until("the invite", "rooms.list", json!({}), |list| {
        let all = list["rooms"].as_array().unwrap();
        all.iter()
            .any(|one| one["id"] == *room && one["invited"] == true)
    })
    .await;
    one.run("rooms.accept", json!({ "room": room })).await;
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
    // It never hears whether the server did it, unless it asks.
    let removed = alice.engine.dispatch("rooms.remove", remove);
    let _ = tokio::time::timeout(Duration::from_secs(50), removed).await;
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

/// The server holds back whatever is addressed to one device, and hands it out later.
fn hold_back(answer: &mut Value, last: &mut Value, holds: bool) {
    let Some(mail) = answer.pointer_mut("/extensions/to_device") else {
        return;
    };
    if holds {
        mail["next_batch"] = last.clone();
        mail["events"] = json!([]);
    } else {
        *last = mail["next_batch"].clone();
    }
}

/// Bob writes, and the server holds the key for it back until Alice has deleted the chat. It comes into her
/// backup then, and has to go from there: the server may have kept the message.
/// `cargo test --test live late_key -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes some minutes"]
async fn a_late_key_of_a_deleted_chat_goes_from_the_backup_too() {
    let Some(server) = server() else { return };
    let to_alice = Liar::new(&server).await;
    let holds = Arc::new(AtomicBool::new(false));
    let (held, last) = (holds.clone(), Mutex::new(Value::Null));
    to_alice.tell(move |path, answer| {
        if path.contains("/sync") {
            let holds = held.load(Ordering::Relaxed);
            hold_back(answer, &mut last.lock().unwrap(), holds);
        }
    });
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&to_alice.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    sleep(Duration::from_secs(2)).await;
    holds.store(true, Ordering::Relaxed);
    let send = json!({ "room": room, "text": "The last word" });
    bob.run("timeline.send", send).await;
    sleep(Duration::from_secs(3)).await;
    alice.run("rooms.leave", json!({ "room": room })).await;
    sleep(Duration::from_secs(5)).await;
    let hand = ByHand::new(&server, &alice_id).await;
    let in_backup = async || {
        let now = hand.ask("GET", "room_keys/version", Value::Null).await;
        let version = now["version"].as_str().unwrap();
        let path = format!("room_keys/keys?version={version}");
        let keys = hand.ask("GET", &path, Value::Null).await;
        let of_it = keys["rooms"][&room]["sessions"].as_object();
        of_it.map_or(0, |all| all.len())
    };
    assert_eq!(in_backup().await, 0);

    holds.store(false, Ordering::Relaxed);
    let mut came = false;
    for _ in 0..60 {
        came = in_backup().await > 0;
        if came {
            break;
        }
        sleep(Duration::from_millis(500)).await;
    }
    assert!(
        came,
        "the key never came into the backup, so this shows nothing"
    );
    // Anything that happens has it look for what was deleted.
    let other = group(&alice, &[]).await;
    for _ in 0..50 {
        if in_backup().await == 0 {
            return;
        }
        let send = json!({ "room": other, "text": "Something else" });
        alice.run("timeline.send", send).await;
        sleep(Duration::from_secs(5)).await;
    }
    panic!("the key is still in the backup");
}

/// The laptop is closed before it has read what the phone told it. The phone says it only once by itself.
/// `cargo test --test live asks_for_it -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes some minutes"]
async fn a_new_device_that_heard_nothing_asks_for_it() {
    let Some(server) = server() else { return };
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let carol = "@carol:pqc.localhost";
    let block = json!({ "user": carol, "on": true });
    phone.run("people.block", block).await;
    let to_laptop = Liar::new(&server).await;
    let loses = Arc::new(AtomicBool::new(true));
    let lost = loses.clone();
    to_laptop.tell(move |path, answer| {
        // It has only the phone to hear it from.
        if path.contains("m.ignored_user_list") {
            *answer = json!({});
        }
        if let Some(all) = answer.pointer_mut("/extensions/account_data/global") {
            let all = all.as_array_mut().unwrap();
            all.retain(|one| one["type"] != "m.ignored_user_list");
        }
        if lost.load(Ordering::Relaxed)
            && let Some(mail) = answer.pointer_mut("/extensions/to_device/events")
        {
            *mail = json!([]);
        }
    });
    let laptop = signs_in(&to_laptop.address, &alice_id, &recovery).await;
    sleep(Duration::from_secs(15)).await;
    loses.store(false, Ordering::Relaxed);
    let blocked = laptop.run("people.blocked", json!({})).await;
    assert_eq!(blocked["people"], json!([]), "it knows it already");
    sleep(Duration::from_secs(125)).await;
    // It looks when it's opened, and now and then.
    let laptop = laptop.starts_again().await;
    laptop
        .until("whom she blocked", "people.blocked", json!({}), |list| {
            list["people"] == json!([carol])
        })
        .await;
}

/// The phone was the only device, and it's lost. The new one goes by what was chosen there.
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_about_receipts_outlives_the_only_device() {
    let Some(server) = server() else { return };
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let off = json!({ "on": false });
    phone.run("account.set_receipts", off).await;
    let token = crate::token_of(&server, &alice_id).await;
    let place = format!("/user/{alice_id}/account_data/io.github.orion2809.aside");
    while crate::ask(&server, &token, &place).await.0 != 200 {
        sleep(Duration::from_millis(300)).await;
    }
    drop(phone);
    let new = signs_in(&server, &alice_id, &recovery).await;
    new.until("the choice", "account.receipts", json!({}), |answer| {
        answer["on"] == false
    })
    .await;
}

/// Bob has heard that Alice left, and the server hasn't. Until the app opens again she gets another name from another
/// device, which the server writes down as if she had come in anew.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_name_keeps_nobody_in_a_group_that_they_left() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    for (who, text) in [(&alice, "Here I am"), (&bob, "Good to have you")] {
        let send = json!({ "room": room, "text": text });
        who.run("timeline.send", send).await;
        alice.sees(&room, text).await;
    }
    line.set(|request| {
        request
            .ends_with("/leave")
            .then(|| (502, json!({ "errcode": "M_UNKNOWN" })))
    });
    let leave = json!({ "room": room });
    let _ = alice.engine.dispatch("rooms.leave", leave).await;
    sleep(Duration::from_secs(12)).await;
    let hand = ByHand::new(&server, &alice_id).await;
    let name = json!({ "displayname": "Alice the second" });
    let path = format!("profile/{alice_id}/displayname");
    hand.ask("PUT", &path, name).await;
    let is_in = async || {
        let all = hand.ask("GET", "joined_rooms", Value::Null).await;
        let all = all["joined_rooms"].as_array().unwrap();
        all.iter().any(|one| one == room.as_str())
    };
    assert!(is_in().await, "the server took it, so this shows nothing");
    let alice = alice.starts_again().await;
    line.set(|_| None);
    for _ in 0..90 {
        if !is_in().await {
            let list = alice.run("rooms.list", json!({})).await;
            let all = list["rooms"].as_array().unwrap();
            assert!(all.iter().all(|one| one["id"] != room.as_str()), "{list:#}");
            return;
        }
        sleep(Duration::from_secs(1)).await;
    }
    panic!("she's still in it");
}

/// The server gives out no keys of the tablet, so neither of the others can tell it who is in a group. That's no reason
/// to tell each other without end.
#[tokio::test(flavor = "multi_thread")]
async fn two_devices_tell_each_other_once_if_a_third_cant_be_reached() {
    let Some(server) = server() else { return };
    let (to_phone, to_laptop) = tokio::join!(Liar::new(&server), Liar::new(&server));
    let without = Arc::new(Mutex::new(String::new()));
    for to in [&to_phone, &to_laptop] {
        let without = without.clone();
        to.tell(move |path, answer| {
            if path.contains("/keys/claim")
                && let Some(all) = answer["one_time_keys"].as_object_mut()
            {
                let without = without.lock().unwrap();
                for of in all.values_mut().filter_map(Value::as_object_mut) {
                    of.remove(&*without);
                }
            }
        });
    }
    let lines = tokio::join!(
        Between::new(&to_phone.address),
        Between::new(&to_laptop.address)
    );
    let sent = Arc::new(AtomicUsize::new(0));
    for line in [&lines.0, &lines.1] {
        let sent = sent.clone();
        line.set(move |request| {
            if request.contains("/sendToDevice/") {
                sent.fetch_add(1, Ordering::Relaxed);
            }
            None
        });
    }
    let ((phone, alice_id, recovery), (bob, bob_id, _)) = tokio::join!(
        register(&lines.0.address, "alice"),
        register(&server, "bob")
    );
    let _laptop = signs_in(&lines.1.address, &alice_id, &recovery).await;
    let tablet = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    let state = tablet.run("account.login", sign_in).await;
    *without.lock().unwrap() = state["device_id"].as_str().unwrap().to_owned();
    let unlock = json!({ "recovery_key": recovery });
    tablet.run("trust.unlock_recovery", unlock).await;
    let room = group(&phone, &[(&bob, &bob_id)]).await;
    let send = json!({ "room": room, "text": "Here we are" });
    phone.run("timeline.send", send).await;
    bob.sees(&room, "Here we are").await;
    sleep(Duration::from_secs(20)).await;
    sent.store(0, Ordering::Relaxed);
    sleep(Duration::from_secs(20)).await;
    let sent = sent.load(Ordering::Relaxed);
    assert!(sent < 8, "{sent} in twenty seconds");
}
