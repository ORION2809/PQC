//! Someone adds a device to the account.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

use crate::{
    Between, ByHand, Device, PASSWORD, chat,
    forger::{Liar, each_note},
    register, server,
};

/// The other devices learn of it, also if the server keeps quiet about it, until the user says that
/// it's theirs. The question itself comes an hour later.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_device_is_news_until_its_owner_knows_it() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let (alice, alice_id, recovery) = register(&liar.address, "alice").await;
    liar.tell(|path, answer| {
        if path.split('?').next().unwrap().ends_with("/v3/devices") {
            answer["devices"]
                .as_array_mut()
                .unwrap()
                .retain(|one| one["display_name"] != "Thief");
        }
    });
    let list = alice.run("trust.devices", json!({})).await;
    assert_eq!(list["devices"].as_array().unwrap().len(), 1, "{list:#}");

    let other = Device::new().await;
    let login =
        json!({ "server": server, "username": alice_id, "password": PASSWORD, "device": "Thief" });
    other.run("account.login", login).await;
    other
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let other_id = other.run("app.state", json!({})).await["device_id"].clone();
    let find = |list: &Value| -> Option<Value> {
        let all = list["devices"].as_array().unwrap();
        all.iter().find(|one| one["id"] == other_id).cloned()
    };
    let list = alice
        .until("the new device", "trust.devices", json!({}), |list| {
            find(list).is_some_and(|one| one["added"].is_u64())
        })
        .await;
    let found = find(&list).unwrap();
    assert_eq!(
        (&found["approved"], &found["this"]),
        (&json!(true), &json!(false))
    );
    let state = alice.run("app.state", json!({})).await;
    assert_eq!(state["new_devices"], json!([]));

    // For the new one, the first is no news.
    let list = other.run("trust.devices", json!({})).await;
    for one in list["devices"].as_array().unwrap() {
        assert_eq!(one["added"], Value::Null, "{list:#}");
    }

    // The name alone isn't enough: the server could give it another key.
    alice
        .run("trust.know_devices", json!({ "devices": [other_id] }))
        .await;
    let list = alice.run("trust.devices", json!({})).await;
    assert!(find(&list).unwrap()["added"].is_u64(), "{list:#}");
    let known = json!({ "devices": [find(&list).unwrap()["mark"]] });
    alice.run("trust.know_devices", known).await;
    let list = alice.run("trust.devices", json!({})).await;
    assert_eq!(find(&list).unwrap()["added"], Value::Null);

    // The server hides it well while the list is open, and gives it out again afterwards.
    let hidden = other_id.as_str().unwrap().to_owned();
    liar.tell(move |path, answer| {
        let all = answer["devices"].as_array_mut();
        if let Some(all) = all.filter(|_| path.contains("/v3/devices")) {
            all.retain(|one| one["device_id"] != hidden);
        }
        let all = answer["device_keys"].as_object_mut();
        for one in all.into_iter().flat_map(|all| all.values_mut()) {
            one.as_object_mut().unwrap().remove(&hidden);
        }
    });
    let list = alice.run("trust.devices", json!({})).await;
    assert!(find(&list).is_none(), "{list:#}");
    liar.tell(|_, _| ());
    // With one more device, the app asks for the keys again.
    let third = Device::new().await;
    let login = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    third.run("account.login", login).await;
    alice
        .until("the news", "trust.devices", json!({}), |list| {
            find(list).is_some_and(|one| one["added"].is_u64())
        })
        .await;
}

/// Nothing gets through any more once the password is changed, as if the app were closed there. The
/// other devices are out all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_password_that_is_cut_short_leaves_nobody_else_in() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (phone, user, recovery) = register(&between.address, "phone").await;
    let mut laptop = Device::new().await;
    let login = json!({ "server": server, "username": user, "password": PASSWORD });
    laptop.run("account.login", login).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let changed = AtomicBool::new(false);
    between.set(move |request| {
        changed.fetch_or(request.ends_with("/account/password"), Ordering::SeqCst);
        let late = changed.load(Ordering::SeqCst) && request.contains("/delete_devices");
        late.then_some((403, json!({ "errcode": "M_FORBIDDEN", "error": "Not now" })))
    });

    let wrong = json!({ "old": "not this one", "new": "another horse battery 43", "sign_out_others": true });
    let wrong = phone
        .engine
        .dispatch("account.change_password", wrong)
        .await;
    assert_eq!(wrong.unwrap_err().code, "wrong_password");
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");

    let args =
        json!({ "old": PASSWORD, "new": "another horse battery 43", "sign_out_others": true });
    let _ = phone.engine.dispatch("account.change_password", args).await;
    laptop.event("account.signed_out_by_server", |_| true).await;
}

/// Whoever signs in on another device has only the server there to ask who their contacts are. The phone
/// knows better, and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_hears_from_the_old_one_who_somebody_is() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((phone, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&liar.address, "alice"), register(&server, "bob"));
    let is_frozen = Arc::new(AtomicBool::new(false));
    let (frozen, bobs, before) = (is_frozen.clone(), bob_id.clone(), Mutex::new(Value::Null));
    liar.tell(move |path, answer| {
        if !path.contains("/keys/query") || answer["master_keys"][&bobs].is_null() {
            return;
        }
        let mut before = before.lock().unwrap();
        if !frozen.load(Ordering::Relaxed) {
            *before = answer.clone();
        }
        for kind in ["master_keys", "self_signing_keys", "device_keys"] {
            answer[kind][&bobs] = before[kind][&bobs].clone();
        }
    });
    let room = chat(&phone, &bob, &bob_id).await;
    phone
        .run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    bob.sees(&room, "Hello").await;

    // From now on two people are Bob: the phone sees the one from before, and the laptop another one.
    is_frozen.store(true, Ordering::Relaxed);
    bob.run("trust.start_over", json!({ "password": PASSWORD }))
        .await;
    bob.run("trust.create_recovery", json!({})).await;

    // The laptop doesn't get the note either that the phone left on the server about Bob.
    let other_liar = Liar::new(&server).await;
    other_liar.tell(|_, answer| each_note(answer, &|_| None));
    let laptop = Device::new().await;
    let address = &other_liar.address;
    let sign_in = json!({ "server": address, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let args = json!({ "room": room });
    let shown = laptop
        .until("the other Bob", "trust.changed", args.clone(), |changed| {
            changed["people"][0]["user"] == *bob_id
        })
        .await;
    assert_eq!(shown["people"][0]["otherwise"], true, "{shown:#}");
    assert_eq!(shown["people"][0]["own_device"], true, "{shown:#}");
    laptop.run("timeline.open", json!({ "room": room })).await;
    let send = json!({ "room": room, "text": "Who are you?" });
    let sent = laptop.engine.dispatch("timeline.send", send).await;
    assert_eq!(sent.unwrap_err().code, "identity_changed");

    let accept = json!({ "user": bob_id, "identity": shown["people"][0]["identity"] });
    laptop.run("trust.accept_identity", accept).await;
    let changed = laptop.run("trust.changed", args).await;
    assert_eq!(changed["people"], json!([]));
    laptop
        .run(
            "timeline.send",
            json!({ "room": room, "text": "I asked you" }),
        )
        .await;
    bob.sees(&room, "I asked you").await;
}

/// The server has no key for the new device at first, so the phone can't tell it anything. It has to try
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_that_wasnt_reached_hears_it_later() {
    let Some(server) = server() else { return };
    let (line, other_line) = (Between::new(&server).await, Between::new(&server).await);
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let carol = "@carol:pqc.localhost";
    let block = json!({ "user": carol, "on": true });
    phone.run("people.block", block).await;
    let no_key = json!({ "one_time_keys": {}, "failures": {} });
    line.set(move |request| {
        let asks = request.contains("/keys/claim");
        asks.then(|| (200, no_key.clone()))
    });
    // The server hides from the laptop whom she blocked.
    other_line.set(|request| {
        let nothing = json!({ "errcode": "M_NOT_FOUND", "error": "Nothing" });
        let asks = request.starts_with("GET") && request.contains("m.ignored_user_list");
        asks.then_some((404, nothing))
    });
    let laptop = Device::new().await;
    let address = &other_line.address;
    let sign_in = json!({ "server": address, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;
    let blocked = laptop.run("people.blocked", json!({})).await;
    assert_eq!(blocked["people"], json!([]), "it knows it already");
    line.set(|_| None);
    laptop
        .until("whom she blocked", "people.blocked", json!({}), |list| {
            list["people"] == json!([carol])
        })
        .await;
}

/// Whoever has a device that was removed can still approve another one. So once there is a removed one,
/// the question about a new one comes at once, and it hears nothing before the answer.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_removed_device_a_new_one_is_asked_about_at_once() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let carol = "@carol:pqc.localhost";
    let block = json!({ "user": carol, "on": true });
    phone.run("people.block", block).await;
    line.set(|request| {
        let nothing = json!({ "errcode": "M_NOT_FOUND", "error": "Nothing" });
        let asks = request.starts_with("GET") && request.contains("m.ignored_user_list");
        asks.then_some((404, nothing))
    });
    let another = async |address: &str| {
        let device = Device::new().await;
        let sign_in = json!({ "server": address, "username": alice_id, "password": PASSWORD });
        device.run("account.login", sign_in).await;
        let unlock = json!({ "recovery_key": recovery });
        device.run("trust.unlock_recovery", unlock).await;
        let id = device.run("app.state", json!({})).await["device_id"].clone();
        (device, id)
    };
    let (_lost, lost_id) = another(&server).await;
    let has = |list: &Value, id: &Value| {
        let all = list["devices"].as_array().unwrap();
        all.iter().any(|one| one["id"] == *id)
    };
    phone
        .until("the lost one", "trust.devices", json!({}), |list| {
            has(list, &lost_id)
        })
        .await;
    let remove = json!({ "device": lost_id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;

    let (new, new_id) = another(&line.address).await;
    let state = phone
        .until("the question", "app.state", json!({}), |state| {
            state["new_devices"]
                .as_array()
                .is_some_and(|all| !all.is_empty())
        })
        .await;
    assert_eq!(state["new_devices"][0]["id"], new_id);
    assert_eq!(state["new_devices"].as_array().unwrap().len(), 1);
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    let blocked = new.run("people.blocked", json!({})).await;
    assert_eq!(blocked["people"], json!([]), "it knows it already");

    let known = json!({ "devices": [state["new_devices"][0]["mark"]] });
    phone.run("trust.know_devices", known).await;
    new.until("whom she blocked", "people.blocked", json!({}), |list| {
        list["people"] == json!([carol])
    })
    .await;
    let state = phone.run("app.state", json!({})).await;
    assert_eq!(state["new_devices"], json!([]));
}

async fn signs_in(server: &str, user: &str, recovery: &str) -> (Device, String) {
    let device = Device::new().await;
    let sign_in = json!({ "server": server, "username": user, "password": PASSWORD });
    device.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    device.run("trust.unlock_recovery", unlock).await;
    let id = device.run("app.state", json!({})).await["device_id"].clone();
    (device, id.as_str().unwrap().to_owned())
}

async fn makes_recovery(device: &Device) {
    let password = json!({ "password": PASSWORD });
    device.run("account.prove", password).await;
    let key = device.run("trust.create_recovery", json!({})).await["recovery_key"].clone();
    let kept = json!({ "recovery_key": key });
    device.run("trust.recovery_kept", kept).await;
}

async fn has_backup(device: &Device, wanted: bool) {
    let what = format!("a backup: {wanted}");
    device
        .until(&what, "trust.protection", json!({}), |now| {
            now["backup"] == wanted
        })
        .await;
}

/// The thief's device sent a key for the backup, and the server held up the rest until that device was
/// removed and its owner had started over.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_of_a_removed_device_doesnt_take_the_backup_over() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let (thief, id) = signs_in(&server, &alice_id, &recovery).await;
    phone
        .until("the other one", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 2
        })
        .await;
    line.set(|request| {
        let no = json!({ "errcode": "M_FORBIDDEN", "error": "Not now" });
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then_some((403, no))
    });
    makes_recovery(&thief).await;
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    line.set(|_| None);
    let start_over = json!({ "password": PASSWORD });
    phone.run("trust.start_over", start_over).await;
    // It tries a waiting key once more a moment after it has started.
    let phone = phone.starts_again().await;
    tokio::time::sleep(crate::Duration::from_secs(9)).await;
    let now = phone.run("trust.protection", json!({})).await;
    assert_eq!(now["backup"], false, "it has the thief's key");
}

/// Nobody has said yet that this device is theirs, and it makes a new backup.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_device_isnt_believed_after_one_was_removed() {
    let Some(server) = server() else { return };
    let ((phone, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&phone, &bob, &bob_id).await;
    let (_lost, lost) = signs_in(&server, &alice_id, &recovery).await;
    phone
        .until("the lost one", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 2
        })
        .await;
    let remove = json!({ "device": lost, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    let (new, _) = signs_in(&server, &alice_id, &recovery).await;
    let state = phone
        .until("the question", "app.state", json!({}), |state| {
            !state["new_devices"].as_array().unwrap().is_empty()
        })
        .await;
    makes_recovery(&new).await;
    // With a new key to keep, the phone sees that its backup isn't there any more.
    let message = json!({ "room": room, "text": "Hello" });
    bob.run("timeline.send", message).await;
    phone.sees(&room, "Hello").await;
    has_backup(&phone, false).await;
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    has_backup(&phone, false).await;
    let known = json!({ "devices": [state["new_devices"][0]["mark"]] });
    phone.run("trust.know_devices", known).await;
    has_backup(&phone, true).await;
}

/// The server shows a new device one more of the user's devices, which the older one never saw.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_doesnt_take_everyone_for_known() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let (phone, alice_id, recovery) = register(&liar.address, "alice").await;
    let phone_id = phone.run("app.state", json!({})).await["device_id"].clone();
    let thief = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    let state = thief.run("account.login", sign_in).await;
    let hidden = state["device_id"].as_str().unwrap().to_owned();
    let (own, name) = (alice_id.clone(), hidden.clone());
    liar.tell(move |path, answer| {
        let devices = answer["device_keys"][&own].as_object_mut();
        if let Some(devices) = devices.filter(|_| path.contains("/keys/query")) {
            devices.remove(&name);
        }
    });
    let unlock = json!({ "recovery_key": recovery });
    thief.run("trust.unlock_recovery", unlock).await;
    let (tablet, _) = signs_in(&server, &alice_id, &recovery).await;
    let added = |list: &Value, id: &Value| {
        let all = list["devices"].as_array().unwrap();
        let one = all.iter().find(|one| one["id"] == *id);
        one.map(|one| one["added"].clone())
    };
    let hidden = json!(hidden);
    let list = tablet
        .until(
            "that the phone doesn't know one of them",
            "trust.devices",
            json!({}),
            |list| added(list, &hidden).is_some_and(|added| added.is_u64()),
        )
        .await;
    assert_eq!(added(&list, &phone_id), Some(Value::Null), "{list:#}");
}

/// A phone gets lost, and the laptop removes it. The server goes on showing it to the tablet.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_is_out_for_the_other_ones_too() {
    let Some(server) = server() else { return };
    let ((laptop, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let liar = Liar::new(&server).await;
    let (tablet, phone) = (Device::new().await, Device::new().await);
    for (device, address) in [(&phone, &server), (&tablet, &liar.address)] {
        let sign_in = json!({ "server": address, "username": alice_id, "password": PASSWORD });
        device.run("account.login", sign_in).await;
        let unlock = json!({ "recovery_key": recovery });
        device.run("trust.unlock_recovery", unlock).await;
    }
    let room = chat(&laptop, &bob, &bob_id).await;
    let send = |text: &str| json!({ "room": room, "text": text });
    laptop.run("timeline.send", send("one")).await;
    for device in [&phone, &tablet, &bob] {
        device.sees(&room, "one").await;
    }
    tablet.run("timeline.send", send("two")).await;
    phone.sees(&room, "two").await;

    let id = phone.run("app.state", json!({})).await["device_id"].clone();
    let id = id.as_str().unwrap().to_owned();
    let hand = ByHand::new(&server, &bob_id).await;
    let query = json!({ "device_keys": { &alice_id: [] } });
    let all = hand.ask("POST", "keys/query", query).await;
    let keys = all["device_keys"][&alice_id][&id].clone();
    assert!(keys.is_object(), "{all:#}");
    let (own, name) = (alice_id.clone(), id.clone());
    liar.tell(move |path, answer| {
        if path.contains("/keys/query") && answer["device_keys"][&own].is_object() {
            answer["device_keys"][&own][&name] = keys.clone();
        }
    });
    let list = laptop.run("trust.devices", json!({})).await;
    let marks = list["devices"].as_array().unwrap().iter();
    let marks: Vec<_> = marks.map(|one| &one["mark"]).collect();
    laptop
        .run("trust.know_devices", json!({ "devices": marks }))
        .await;
    let remove = json!({ "device": id, "password": PASSWORD });
    laptop.run("trust.remove_device", remove).await;

    // The tablet hears it, and asks an hour later whether that device is really theirs.
    let find = |list: &Value| {
        let all = list["devices"].as_array().unwrap();
        all.iter().find(|one| one["id"] == *id).cloned()
    };
    tablet
        .until(
            "that the phone is out",
            "trust.devices",
            json!({}),
            |list| find(list).is_some_and(|one| one["added"].is_u64()),
        )
        .await;
    let gets = async |text: &str| {
        liar.take(|_| true);
        tablet.run("timeline.send", send(text)).await;
        bob.sees(&room, text).await;
        let given = liar.take(|path| path.contains("/sendToDevice/m.room.encrypted/"));
        assert!(!given.is_empty(), "no new key");
        let gets = |(_, body): &(String, Value)| !body["messages"][&alice_id][&id].is_null();
        given.iter().any(gets)
    };
    assert!(!gets("three").await, "the phone got something");

    // If the user says that it is, it's one of them again.
    let list = tablet.run("trust.devices", json!({})).await;
    let mine = json!({ "devices": [find(&list).unwrap()["mark"]] });
    tablet.run("trust.know_devices", mine).await;
    let list = tablet.run("trust.devices", json!({})).await;
    assert!(find(&list).unwrap()["added"].is_null(), "{list:#}");
    assert!(gets("four").await, "the phone got nothing");
}
