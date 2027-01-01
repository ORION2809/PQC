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

/// The user says that a device isn't theirs. One that is still signed in goes on until it's removed, and the app asks
/// again until then. Of one that has signed out by itself nobody asks any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_strange_device_has_to_be_removed() {
    let Some(server) = server() else { return };
    let (alice, alice_id, recovery) = register(&server, "alice").await;
    for signs_out in [false, true] {
        let other = Device::new().await;
        let login = json!({ "server": server, "username": alice_id, "password": PASSWORD });
        other.run("account.login", login).await;
        let unlock = json!({ "recovery_key": recovery });
        other.run("trust.unlock_recovery", unlock).await;
        let id = other.run("app.state", json!({})).await["device_id"].clone();
        let find = |list: &Value| -> Option<Value> {
            let all = list["devices"].as_array().unwrap();
            all.iter().find(|one| one["id"] == id).cloned()
        };
        let is_new = |list: &Value| find(list).is_some_and(|one| one["added"].is_u64());
        let list = "trust.devices";
        let found = alice.until("the new one", list, json!({}), is_new).await;
        let mark = find(&found).unwrap()["mark"].clone();
        if signs_out {
            other.run("account.logout", json!({})).await;
            let is_gone = |list: &Value| find(list).is_none();
            alice
                .until("that it's gone", list, json!({}), is_gone)
                .await;
        }
        let strange = json!({ "device": mark });
        // Once one was removed, it's asked at once.
        if signs_out {
            let state = alice.run("app.state", json!({})).await;
            assert_eq!(state["new_devices"][0]["id"], id);
        }
        alice.run("trust.strange_device", strange).await;
        let state = alice.run("app.state", json!({})).await;
        let asked = state["new_devices"].as_array().unwrap();
        if signs_out {
            assert!(asked.is_empty(), "{asked:#?}");
            continue;
        }
        // One that is still there would hear of it, and could be first. So it has to be removed.
        let is_cut = |one: &Value| one["cut"] == true;
        assert!(!asked.iter().any(is_cut), "{asked:#?}");
        let found = alice.run(list, json!({})).await;
        assert!(is_new(&found), "{found:#?}");
        let remove = json!({ "device": id, "password": PASSWORD });
        alice.run("trust.remove_device", remove).await;
        let state = alice.run("app.state", json!({})).await;
        assert_eq!(state["new_devices"], json!([]));
    }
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
    let wrong = json!({ "old": "not this one", "new": "another horse battery 43", "sign_out_others": true });
    let wrong = phone
        .engine
        .dispatch("account.change_password", wrong)
        .await;
    assert_eq!(wrong.unwrap_err().code, "wrong_password");
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");

    // The new password is shown to the server once before, to hear whether it takes it.
    let (asked, changed) = (AtomicBool::new(false), AtomicBool::new(false));
    between.set(move |request| {
        let removes = request.contains("/delete_devices");
        asked.fetch_or(removes, Ordering::SeqCst);
        let changes = request.ends_with("/account/password") && asked.load(Ordering::SeqCst);
        changed.fetch_or(changes, Ordering::SeqCst);
        let late = removes && changed.load(Ordering::SeqCst);
        late.then_some((403, json!({ "errcode": "M_FORBIDDEN", "error": "Not now" })))
    });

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
    // The server hides from the laptop whom she blocked. And if the laptop sent something first, the phone
    // could answer without such a key.
    let no_key = json!({ "one_time_keys": {}, "failures": {} });
    other_line.set(move |request| {
        if request.contains("/keys/claim") {
            return Some((200, no_key.clone()));
        }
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
    // Nor does it get to read what the phone writes meanwhile.
    let room = crate::group(&phone, &[]).await;
    let send = |text: &str| json!({ "room": room, "text": text });
    phone.run("timeline.send", send("Too early")).await;
    phone.sees(&room, "Too early").await;
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    let list = new.run("timeline.open", json!({ "room": room })).await;
    let read = crate::find(list["items"].as_array().unwrap(), "Too early");
    assert!(read.is_none(), "{read:?}");

    let known = json!({ "devices": [state["new_devices"][0]["mark"]] });
    phone.run("trust.know_devices", known).await;
    phone.run("timeline.send", send("For all of mine")).await;
    new.sees(&room, "For all of mine").await;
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

/// A new chat with a message, so that there's a new key.
async fn writes(device: &Device) {
    let room = crate::group(device, &[]).await;
    let send = json!({ "room": room, "text": "Something new" });
    device.run("timeline.send", send).await;
    device.sees(&room, "Something new").await;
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
    // The old backup stays at the server, as if that had refused to delete it.
    let refused = Arc::new(Mutex::new(0));
    let count = refused.clone();
    line.set(move |request| {
        let is_it = request.starts_with("DELETE") && request.contains("/room_keys/");
        is_it.then(|| {
            *count.lock().unwrap() += 1;
            (403, json!({ "errcode": "M_FORBIDDEN", "error": "Not now" }))
        })
    });
    let start_over = json!({ "password": PASSWORD });
    // The new identity is there. That the old backup isn't gone may be said.
    let _ = phone.engine.dispatch("trust.start_over", start_over).await;
    assert!(*refused.lock().unwrap() > 0, "nobody tried to delete it");
    // It tries a waiting key once more a moment after it has started.
    let phone = phone.starts_again().await;
    tokio::time::sleep(crate::Duration::from_secs(9)).await;
    let now = phone.run("trust.protection", json!({})).await;
    assert_eq!(now["backup"], false, "it has the thief's key");
}

type Held = Arc<Mutex<Option<Vec<Value>>>>;

/// A server that holds back what is for one device alone as long as the first one of these has a list, and passes on
/// what is in the second one.
fn holds(line: &Liar) -> (Held, Arc<Mutex<Vec<Value>>>) {
    let (held, freed, mut change) = holding();
    line.tell(move |_, answer| change(answer));
    (held, freed)
}

/// The same for a server that lies about something else, too.
pub(crate) fn holding() -> (Held, Arc<Mutex<Vec<Value>>>, impl FnMut(&mut Value) + Send) {
    let held: Held = Arc::default();
    let freed: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (hold, free) = (held.clone(), freed.clone());
    let mut last = Value::Null;
    let change = move |answer: &mut Value| {
        if answer["extensions"].is_object() {
            // Nothing is there when nothing came.
            let notes = &mut answer["extensions"]["to_device"];
            if notes["next_batch"].is_string() {
                last = notes["next_batch"].clone();
            } else if last.is_string() {
                *notes = json!({ "next_batch": last, "events": [] });
            }
        }
        if let Some(Value::Array(notes)) = answer.pointer_mut("/extensions/to_device/events") {
            if let Some(held) = &mut *hold.lock().unwrap() {
                held.append(notes);
            } else {
                notes.splice(..0, free.lock().unwrap().drain(..));
            }
        }
    };
    (held, freed, change)
}

/// The tablet makes a new key for the backup and gives it to a device that is lost a moment later. The server keeps
/// that from the phone, on which the user removes the lost one: it says that the older key isn't to be trusted.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_can_have_a_key_that_nobody_told_the_phone_about() {
    let Some(server) = server() else { return };
    let to_phone = Liar::new(&server).await;
    let ((phone, alice_id, recovery), (bob, _, _)) = tokio::join!(
        register(&to_phone.address, "alice"),
        register(&server, "bob")
    );
    let (tablet, tablet_id) = signs_in(&server, &alice_id, &recovery).await;
    let its = |list: &Value| {
        let mut all = list["devices"].as_array().unwrap().iter();
        all.find(|one| one["id"] == *tablet_id)
            .map(|one| one["mark"].clone())
    };
    let is_there = |list: &Value| its(list).is_some_and(|mark| mark.is_string());
    let list = phone.until("the tablet", "trust.devices", json!({}), is_there);
    // Else its key would wait until the user says that the tablet is theirs.
    let known = json!({ "devices": [its(&list.await).unwrap()] });
    phone.run("trust.know_devices", known).await;
    let (_lost, lost_id) = signs_in(&server, &alice_id, &recovery).await;
    for one in [&phone, &tablet] {
        one.until("all three", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 3
        })
        .await;
    }
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    let (held, freed) = holds(&to_phone);
    *held.lock().unwrap() = Some(Vec::new());
    makes_recovery(&tablet).await;
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    let remove = json!({ "device": lost_id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    tokio::time::sleep(crate::Duration::from_secs(2)).await;
    let all = held.lock().unwrap().take().unwrap();
    assert!(!all.is_empty());
    freed.lock().unwrap().extend(all);
    // The server answers when there's something new.
    writes(&phone).await;
    tokio::time::sleep(crate::Duration::from_secs(6)).await;
    assert!(freed.lock().unwrap().is_empty(), "they never came");
    let is_shared = |now: &Value| now["backup"] == true && now["backup_shared"] == true;
    phone
        .until("the tablet's key", "trust.protection", json!({}), is_shared)
        .await;

    // What only the backup has could be from the lost device. So it stays closed.
    to_phone.tell(|_, answer| {
        if let Some(notes) = answer.pointer_mut("/extensions/to_device/events") {
            *notes = json!([]);
        }
    });
    let room = crate::chat(&bob, &tablet, &alice_id).await;
    let send = json!({ "room": room, "text": "It's me" });
    bob.run("timeline.send", send).await;
    tablet.sees(&room, "It's me").await;
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    phone
        .until("the chat", "rooms.list", json!({}), |list| {
            list.to_string().contains(&room)
        })
        .await;
    let open = json!({ "room": room });
    phone.run("timeline.open", open.clone()).await;
    tokio::time::sleep(crate::Duration::from_secs(6)).await;
    let all = phone.run("timeline.open", open).await;
    assert!(!all["items"].to_string().contains("It's me"), "{all:#}");
}

/// The server holds back the key that the tablet gives to the phone. The user removes a lost device and makes a
/// new recovery key. Then the server brings out the old backup and that key.
#[tokio::test(flavor = "multi_thread")]
async fn no_old_key_takes_the_backup_over() {
    let Some(server) = server() else { return };
    let to_phone = Liar::new(&server).await;
    let line = Between::new(&to_phone.address).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let token = crate::token_of(&server, &alice_id).await;
    let (_, old) = crate::ask(&server, &token, "/room_keys/version").await;
    assert!(old["auth_data"].is_object(), "{old}");
    let (held, freed) = holds(&to_phone);
    *held.lock().unwrap() = Some(Vec::new());
    let (_tablet, _) = signs_in(&server, &alice_id, &recovery).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;
    assert!(!held.lock().unwrap().as_ref().unwrap().is_empty());
    makes_recovery(&phone).await;
    has_backup(&phone, true).await;

    let shown = old.clone();
    line.set(move |request| {
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then(|| (200, shown.clone()))
    });
    to_phone.take(|_| true);
    let all = held.lock().unwrap().take().unwrap();
    freed.lock().unwrap().extend(all);
    // The server answers when there's something new.
    writes(&phone).await;
    tokio::time::sleep(crate::Duration::from_secs(6)).await;
    assert!(freed.lock().unwrap().is_empty(), "they never came");
    // A new key, for a new chat.
    writes(&phone).await;
    tokio::time::sleep(crate::Duration::from_secs(6)).await;
    let version = format!("version={}", old["version"].as_str().unwrap());
    let closed = to_phone.take(|path| path.contains("/room_keys/keys") && path.contains(&version));
    assert!(closed.is_empty(), "{closed:?}");
}

/// The thief's device made a key for the backup before it was removed, and the tablet took it. The tablet passes
/// it on to the phone, whose user has removed that device and made a new recovery key. The server helps.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_passes_on_the_key_of_a_removed_device() {
    let Some(server) = server() else { return };
    let to_phone = Liar::new(&server).await;
    let line = Between::new(&to_phone.address).await;
    let (phone, alice_id, recovery) = register(&line.address, "alice").await;
    let token = crate::token_of(&server, &alice_id).await;
    let (_, first) = crate::ask(&server, &token, "/room_keys/version").await;
    let (tablet, _) = signs_in(&server, &alice_id, &recovery).await;
    let (thief, id) = signs_in(&server, &alice_id, &recovery).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;
    let held = Arc::new(Mutex::new(Some(Vec::<Value>::new())));
    let hold = held.clone();
    let freed = Arc::new(Mutex::new(Vec::<Value>::new()));
    let free = freed.clone();
    to_phone.tell(move |_, answer| {
        if let Some(Value::Array(notes)) = answer.pointer_mut("/extensions/to_device/events") {
            if let Some(held) = &mut *hold.lock().unwrap() {
                held.append(notes);
            } else {
                notes.splice(..0, free.lock().unwrap().drain(..));
            }
        }
    });
    let shown = first.clone();
    line.set(move |request| {
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then(|| (200, shown.clone()))
    });
    makes_recovery(&thief).await;
    let (_, thiefs) = crate::ask(&server, &token, "/room_keys/version").await;
    assert_ne!(thiefs["auth_data"], first["auth_data"]);
    // The tablet uses it now, and gives it to the phone.
    tablet
        .until("the new backup", "trust.protection", json!({}), |now| {
            now["backup"] == true
        })
        .await;
    writes(&tablet).await;
    tokio::time::sleep(crate::Duration::from_secs(65)).await;

    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    line.set(|_| None);
    makes_recovery(&phone).await;
    has_backup(&phone, true).await;
    let (_, new) = crate::ask(&server, &token, "/room_keys/version").await;
    assert_ne!(new["auth_data"], thiefs["auth_data"]);
    // With its first new key it looks whether that backup is still there. After that it doesn't for hours.
    writes(&phone).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;

    let shown = thiefs.clone();
    line.set(move |request| {
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then(|| (200, shown.clone()))
    });
    to_phone.take(|_| true);
    let all = held.lock().unwrap().take().unwrap();
    assert!(!all.is_empty());
    freed.lock().unwrap().extend(all);
    for _ in 0..2 {
        // The server answers when there's something new.
        let known = json!({ "on": false });
        tablet.run("account.set_receipts", known).await;
        writes(&phone).await;
        tokio::time::sleep(crate::Duration::from_secs(6)).await;
    }
    assert!(freed.lock().unwrap().is_empty(), "they never came");
    let version = format!("version={}", thiefs["version"].as_str().unwrap());
    let closed = to_phone.take(|path| path.contains("/room_keys/keys") && path.contains(&version));
    assert!(closed.is_empty(), "{closed:?}");
    let now = phone.run("trust.protection", json!({})).await;
    assert_eq!(now["backup"], true, "it left its own key");
}

/// Whoever has a device that was removed knows the key of the backup, and can put keys there that say they're from
/// a contact. The other devices take nothing from there until there's a new key.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_taken_from_a_backup_that_a_removed_device_can_write_to() {
    let Some(server) = server() else { return };
    let to_phone = Liar::new(&server).await;
    let ((phone, alice_id, recovery), (bob, _, _)) = tokio::join!(
        register(&to_phone.address, "alice"),
        register(&server, "bob")
    );
    let (tablet, tablet_id) = signs_in(&server, &alice_id, &recovery).await;
    let its = |list: &Value| {
        let mut all = list["devices"].as_array().unwrap().iter();
        all.find(|one| one["id"] == *tablet_id)
            .map(|one| one["mark"].clone())
    };
    let is_there = |list: &Value| its(list).is_some_and(|mark| mark.is_string());
    let list = phone.until("the tablet", "trust.devices", json!({}), is_there);
    let known = json!({ "devices": [its(&list.await).unwrap()] });
    phone.run("trust.know_devices", known).await;
    let (_lost, lost_id) = signs_in(&server, &alice_id, &recovery).await;
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    let remove = json!({ "device": lost_id, "password": PASSWORD });
    tablet.run("trust.remove_device", remove).await;
    tokio::time::sleep(crate::Duration::from_secs(3)).await;
    // The phone hears of it, and gets a message without its key, which is in the backup.
    to_phone.tell(|_, answer| {
        if let Some(notes) = answer.pointer_mut("/extensions/to_device/events") {
            *notes = json!([]);
        }
    });
    let room = crate::chat(&bob, &tablet, &alice_id).await;
    let send = json!({ "room": room, "text": "It's me" });
    bob.run("timeline.send", send).await;
    tablet.sees(&room, "It's me").await;
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    let shown = |all: &Value| all["items"].to_string().contains("It's me");
    let open = json!({ "room": room });
    phone
        .until("the chat", "rooms.list", json!({}), |list| {
            list.to_string().contains(&room)
        })
        .await;
    let all = phone.run("timeline.open", open.clone()).await;
    assert!(!shown(&all), "{all:#}");
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    let all = phone.run("timeline.open", open.clone()).await;
    assert!(!shown(&all), "{all:#}");

    // With a new key everything that the tablet has goes there again.
    to_phone.be_honest();
    makes_recovery(&tablet).await;
    phone
        .until("the message", "timeline.open", open, shown)
        .await;
}

/// A phone was lost and removed. Whoever has it could write into the backup, so what the new one gets from there
/// says nothing about who wrote a message. The laptop was there all the time, and says it.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_lost_phone_the_laptop_says_who_wrote_the_older_messages() {
    let Some(server) = server() else { return };
    let ((laptop, alice_id, recovery), (bob, _, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let mine = async |id: &str| {
        let mark = |list: &Value| {
            let mut all = list["devices"].as_array().unwrap().iter();
            all.find(|one| one["id"] == id)
                .map(|one| one["mark"].clone())
        };
        let is_there = |list: &Value| mark(list).is_some_and(|mark| mark.is_string());
        let list = laptop.until("the other one", "trust.devices", json!({}), is_there);
        let known = json!({ "devices": [mark(&list.await).unwrap()] });
        laptop.run("trust.know_devices", known).await;
    };
    let (lost, lost_id) = signs_in(&server, &alice_id, &recovery).await;
    mine(&lost_id).await;
    let room = crate::chat(&bob, &laptop, &alice_id).await;
    let send = json!({ "room": room, "text": "From before" });
    bob.run("timeline.send", send).await;
    laptop.sees(&room, "From before").await;
    lost.sees(&room, "From before").await;
    has_backup(&laptop, true).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;
    let remove = json!({ "device": lost_id, "password": PASSWORD });
    laptop.run("trust.remove_device", remove).await;

    let (phone, phone_id) = signs_in(&server, &alice_id, &recovery).await;
    mine(&phone_id).await;
    let open = json!({ "room": room });
    phone
        .until("who wrote it", "timeline.open", open, |all| {
            let items = all["items"].as_array().unwrap();
            crate::find(items, "From before").is_some_and(|one| one["warning"].is_null())
        })
        .await;
}

/// The tablet hears of the new key, and the server goes on showing the old backup, or calls the new one like the
/// old one. Nothing more may be closed with the old key.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_closed_with_a_key_that_is_over() {
    let Some(server) = server() else { return };
    let to_tablet = Liar::new(&server).await;
    let line = Between::new(&to_tablet.address).await;
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let (tablet, _) = signs_in(&line.address, &alice_id, &recovery).await;
    has_backup(&tablet, true).await;
    tokio::time::sleep(crate::Duration::from_secs(2)).await;
    let token = crate::token_of(&server, &alice_id).await;
    let (_, old) = crate::ask(&server, &token, "/room_keys/version").await;
    let shown = old.clone();
    line.set(move |request| {
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then(|| (200, shown.clone()))
    });
    makes_recovery(&phone).await;
    has_backup(&tablet, false).await;
    to_tablet.take(|_| true);
    writes(&tablet).await;
    tokio::time::sleep(crate::Duration::from_secs(5)).await;
    let closed = to_tablet.take(|path| path.contains("/room_keys/keys"));
    assert!(closed.is_empty(), "{closed:?}");

    // It's the new one, under the old name.
    let (_, mut new) = crate::ask(&server, &token, "/room_keys/version").await;
    assert_ne!(new["auth_data"], old["auth_data"]);
    new["version"] = old["version"].clone();
    line.set(move |request| {
        if request.starts_with("PUT") && request.contains("/room_keys/keys") {
            return Some((200, json!({ "etag": "1", "count": 1 })));
        }
        let asks = request.starts_with("GET") && request.ends_with("/room_keys/version");
        asks.then(|| (200, new.clone()))
    });
    let tablet = tablet.starts_again().await;
    has_backup(&tablet, true).await;
}

/// The server says that there's no backup and no recovery key any more, and somebody has the open app in their
/// hands.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_recovery_key_needs_the_password_whatever_the_server_says() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let (phone, _, _) = register(&line.address, "alice").await;
    line.set(|request| {
        let nothing = json!({ "errcode": "M_NOT_FOUND", "error": "Nothing" });
        let asks = request.contains("/room_keys/") || request.contains("m.secret_storage");
        asks.then_some((404, nothing))
    });
    writes(&phone).await;
    has_backup(&phone, false).await;
    let made = phone.engine.dispatch("trust.create_recovery", json!({}));
    assert_eq!(made.await.unwrap_err().code, "needs_proof");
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
    let line = Between::new(&server).await;
    let ((laptop, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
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
    // What it says right then gets lost.
    line.set(|request| {
        let lost = request.contains("/sendToDevice/");
        lost.then(|| (500, json!({ "errcode": "M_UNKNOWN", "error": "Lost" })))
    });
    laptop.run("trust.remove_device", remove).await;
    tokio::time::sleep(crate::Duration::from_secs(6)).await;
    line.set(|_| None);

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

/// Somebody has an old tablet of Alice's, with an app of their own making. It tells her phone that she removed her laptop.
/// Once she has said that the laptop is hers, that can't be said again and again.
#[tokio::test(flavor = "multi_thread")]
async fn one_device_cant_keep_two_others_apart() {
    let Some(server) = server() else { return };
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let (laptop, laptop_id) = signs_in(&server, &alice_id, &recovery).await;
    let tablet = crate::Anyone::as_another_of(&server, &alice_id, &recovery).await;
    let of = |list: &Value, id: &str, what: &str| {
        let mut all = list["devices"].as_array().unwrap().iter();
        let one = all.find(|one| one["id"] == *id);
        one.map(|one| one[what].clone()).unwrap_or_default()
    };
    let tablet_id = tablet.client.device_id().unwrap().to_string();
    let both = |list: &Value| {
        let is_there = |id| of(list, id, "approved") == true;
        is_there(&laptop_id) && is_there(&tablet_id)
    };
    let list = phone.until("both", "trust.devices", json!({}), both).await;
    let marks = [&laptop_id, &tablet_id].map(|id| of(&list, id, "mark"));
    phone
        .run("trust.know_devices", json!({ "devices": marks }))
        .await;
    let room = crate::group(&phone, &[]).await;
    let says = async |text: &str| {
        let send = json!({ "room": room, "text": text });
        phone.run("timeline.send", send).await;
        phone.sees(&room, text).await;
    };
    says("The first").await;
    laptop.sees(&room, "The first").await;

    let lies = async || {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let out = json!({ "out": { &laptop_id: at.unwrap().as_millis() as u64 } });
        tablet.tell_own("io.github.orion2809.known", out).await;
    };
    let is_asked = |list: &Value| of(list, &laptop_id, "added").is_number();
    for text in ["Shut out", "Asked once more"] {
        lies().await;
        phone
            .until("the question", "trust.devices", json!({}), is_asked)
            .await;
        says(text).await;
        tokio::time::sleep(crate::Duration::from_secs(3)).await;
        let list = laptop.run("timeline.open", json!({ "room": room })).await;
        assert!(!list["items"].to_string().contains(text), "{list:#}");
        let mine = json!({ "devices": [marks[0]] });
        phone.run("trust.know_devices", mine).await;
        let text = format!("It's mine, {text}");
        says(&text).await;
        laptop.sees(&room, &text).await;
    }
    lies().await;
    tokio::time::sleep(crate::Duration::from_secs(4)).await;
    let list = phone.run("trust.devices", json!({})).await;
    assert!(!is_asked(&list), "{list:#}");
    says("The last").await;
    laptop.sees(&room, "The last").await;
}
