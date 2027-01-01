//! Whom somebody blocked is kept by the server, which could write anything there.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{Between, ByHand, Device, PASSWORD, chat, forger::Liar, register, server};

async fn on_the_server(hand: &ByHand, blocked: &[&str]) -> Value {
    let place = format!("user/{}/account_data/m.ignored_user_list", hand.user);
    let start = Instant::now();
    loop {
        let list = hand.ask("GET", &place, Value::Null).await;
        let people: Vec<&str> = match list["ignored_users"].as_object() {
            Some(all) => all.keys().map(String::as_str).collect(),
            None => Vec::new(),
        };
        if people == blocked && list["io.github.orion2809.signed"].is_object() {
            return list;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{list:#}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// It says nothing to the others any more.
async fn is_gone(device: &Device) {
    let passcode = json!({ "passcode": "2718281" });
    device.run("app.set_passcode", passcode).await;
    device.run("app.lock", json!({})).await;
}

async fn put(hand: &ByHand, list: &Value) {
    let place = format!("user/{}/account_data/m.ignored_user_list", hand.user);
    hand.ask("PUT", &place, list.clone()).await;
}

async fn has_blocked(who: &Device, people: &[&str]) {
    who.until("who is blocked", "people.blocked", json!({}), |list| {
        list["people"] == json!(people)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_blocks_nobody_and_lets_nobody_through() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let carol = "@carol:pqc.localhost";
    let room = chat(&alice, &bob, &bob_id).await;
    let hand = ByHand::new(&server, &alice_id).await;
    // Also that nobody is blocked is signed.
    on_the_server(&hand, &[]).await;
    let block = |user: &str, on: bool| json!({ "user": user, "on": on });
    alice.run("people.block", block(carol, true)).await;
    has_blocked(&alice, &[carol]).await;
    let old = on_the_server(&hand, &[carol]).await;

    // Bob is blocked in her name.
    put(&hand, &json!({ "ignored_users": { &bob_id: {} } })).await;
    bob.run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    on_the_server(&hand, &[carol]).await;
    has_blocked(&alice, &[carol]).await;
    bob.run("timeline.send", json!({ "room": room, "text": "Here" }))
        .await;
    alice.sees(&room, "Here").await;
    // The same with what she signed for somebody else.
    let mut forged = old.clone();
    forged["ignored_users"] = json!({ &bob_id: {}, carol: {} });
    let words = forged["io.github.orion2809.signed"]["words"].as_str();
    let words = words.unwrap().replace(carol, &bob_id);
    forged["io.github.orion2809.signed"]["words"] = words.into();
    put(&hand, &forged).await;
    on_the_server(&hand, &[carol]).await;
    has_blocked(&alice, &[carol]).await;

    // An older list, which she did sign, doesn't bring back what she undid.
    alice.run("people.block", block(carol, false)).await;
    on_the_server(&hand, &[]).await;
    put(&hand, &old).await;
    on_the_server(&hand, &[]).await;
    has_blocked(&alice, &[]).await;

    // Her other device goes by what she says, and she by what she says there.
    let laptop = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    alice.run("people.block", block(&bob_id, true)).await;
    has_blocked(&laptop, &[&bob_id]).await;
    laptop.run("people.block", block(&bob_id, false)).await;
    has_blocked(&alice, &[]).await;
}

/// The server says that Bob is blocked, just when Alice signs in on a laptop. That one can't know better.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_signs_nothing_that_only_the_server_says() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, recovery), (_bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let hand = ByHand::new(&server, &alice_id).await;
    on_the_server(&hand, &[]).await;
    let list = json!({ "ignored_users": { &bob_id: {} } });
    line.set(move |request| {
        let asks =
            request.starts_with("GET") && request.contains("/account_data/m.ignored_user_list");
        asks.then(|| (200, list.clone()))
    });
    let laptop = Device::new().await;
    let sign_in = json!({ "server": line.address, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    has_blocked(&laptop, &[]).await;
    has_blocked(&alice, &[]).await;
}

/// One of Alice's devices is removed, and could go on signing. The server shows her laptop only an old list.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_removal_the_devices_say_it_to_each_other() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((phone, alice_id, recovery), (_bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let carol = "@carol:pqc.localhost";
    let hand = ByHand::new(&server, &alice_id).await;
    let block = |user: &str, on: bool| json!({ "user": user, "on": on });
    phone.run("people.block", block(carol, true)).await;
    let old = on_the_server(&hand, &[carol]).await;
    let signs_in = async |server: &str| {
        let device = Device::new().await;
        let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
        device.run("account.login", sign_in).await;
        let key = json!({ "recovery_key": recovery });
        device.run("trust.unlock_recovery", key).await;
        has_blocked(&device, &[carol]).await;
        device
    };
    let laptop = signs_in(&line.address).await;
    let lost = signs_in(&server).await;
    let id = lost.run("app.state", json!({})).await["device_id"].clone();
    let is_there = |list: &Value| {
        let all = list["devices"].as_array().unwrap();
        all.iter().any(|one| one["id"] == id)
    };
    for one in [&phone, &laptop] {
        one.until("the lost one", "trust.devices", json!({}), is_there)
            .await;
    }
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    // From now on only those hear anything that she says are hers.
    let asked = |state: &Value| !state["new_devices"].as_array().unwrap().is_empty();
    let state = phone
        .until("the question", "app.state", json!({}), asked)
        .await;
    let marks = state["new_devices"].as_array().unwrap().iter();
    let known = json!({ "devices": marks.map(|one| &one["mark"]).collect::<Vec<_>>() });
    phone.run("trust.know_devices", known).await;
    laptop
        .until("that it's out", "trust.devices", json!({}), |list| {
            !is_there(list)
        })
        .await;

    line.set(move |request| {
        let asks =
            request.starts_with("GET") && request.contains("/account_data/m.ignored_user_list");
        asks.then(|| (200, old.clone()))
    });
    phone.run("people.block", block(&bob_id, true)).await;
    phone.run("people.block", block(carol, false)).await;
    has_blocked(&laptop, &[&bob_id]).await;
    // The old list was signed, but it's older.
    tokio::time::sleep(Duration::from_secs(5)).await;
    has_blocked(&laptop, &[&bob_id]).await;
    laptop.run("people.block", block(&bob_id, false)).await;
    has_blocked(&phone, &[]).await;
}

/// Her phone is lost and removed. Later she blocks Carol on the laptop and gives that one away. A new device never
/// sees the laptop, and has to believe what the tablet heard from it.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_blocked_on_a_device_that_is_gone_stays_blocked_on_a_new_one() {
    let Some(server) = server() else { return };
    let (tablet, alice_id, recovery) = register(&server, "alice").await;
    let carol = "@carol:pqc.localhost";
    let signs_in = async || {
        let device = Device::new().await;
        let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
        device.run("account.login", sign_in).await;
        let key = json!({ "recovery_key": recovery });
        device.run("trust.unlock_recovery", key).await;
        device
    };
    let lost = signs_in().await;
    let id = lost.run("app.state", json!({})).await["device_id"].clone();
    let laptop = signs_in().await;
    // One question after the other, and both are hers.
    let says_yes = async |to: usize| {
        let there = |list: &Value| list["devices"].as_array().unwrap().len() > to;
        tablet
            .until("the new device", "trust.devices", json!({}), there)
            .await;
        let list = tablet.run("trust.devices", json!({})).await;
        let all = list["devices"].as_array().unwrap().iter();
        let marks: Vec<_> = all.map(|one| one["mark"].clone()).collect();
        let known = json!({ "devices": marks });
        tablet.run("trust.know_devices", known).await;
    };
    says_yes(2).await;
    let remove = json!({ "device": id, "password": PASSWORD });
    tablet.run("trust.remove_device", remove).await;
    laptop
        .until("that it's out", "trust.devices", json!({}), |list| {
            let all = list["devices"].as_array().unwrap();
            all.iter().all(|one| one["id"] != id)
        })
        .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let block = json!({ "user": carol, "on": true });
    laptop.run("people.block", block).await;
    has_blocked(&tablet, &[carol]).await;
    laptop.run("account.logout", json!({})).await;

    let phone = signs_in().await;
    let asked = |state: &Value| !state["new_devices"].as_array().unwrap().is_empty();
    let state = tablet
        .until("the question", "app.state", json!({}), asked)
        .await;
    let marks = state["new_devices"].as_array().unwrap().iter();
    let known = json!({ "devices": marks.map(|one| &one["mark"]).collect::<Vec<_>>() });
    tablet.run("trust.know_devices", known).await;
    has_blocked(&phone, &[carol]).await;
    // And she isn't asked about somebody whom she surely blocked.
    let state = phone.run("app.state", json!({})).await;
    assert_eq!(state["blocked_before"], json!([]));
}

/// Somebody found her recovery key and lets everybody write to her again. She removes their device, that she never
/// said yes to.
#[tokio::test(flavor = "multi_thread")]
async fn what_somebody_elses_device_said_goes_with_it() {
    let Some(server) = server() else { return };
    let (phone, alice_id, recovery) = register(&server, "alice").await;
    let carol = "@carol:pqc.localhost";
    phone
        .run("people.block", json!({ "user": carol, "on": true }))
        .await;
    let theirs = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    theirs.run("account.login", sign_in).await;
    let key = json!({ "recovery_key": recovery });
    theirs.run("trust.unlock_recovery", key).await;
    has_blocked(&theirs, &[carol]).await;
    // By now the phone has seen it.
    phone
        .until("the new device", "trust.devices", json!({}), |list| {
            list["devices"].as_array().unwrap().len() == 2
        })
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let block = json!({ "user": carol, "on": false });
    theirs.run("people.block", block).await;
    has_blocked(&phone, &[]).await;
    let id = theirs.run("app.state", json!({})).await["device_id"].clone();
    let remove = json!({ "device": id, "password": PASSWORD });
    phone.run("trust.remove_device", remove).await;
    has_blocked(&phone, &[carol]).await;
}

/// Alice had blocked Bob, lost everything and starts over. Nobody can check her old words any more, so she's
/// asked, and until then the server's list stays as it is.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_starts_over_is_asked_whom_they_had_blocked() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (_bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let hand = ByHand::new(&server, &alice_id).await;
    let block = json!({ "user": bob_id, "on": true });
    alice.run("people.block", block).await;
    let off = json!({ "on": false });
    alice.run("account.set_receipts", off).await;
    on_the_server(&hand, &[&bob_id]).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    is_gone(&alice).await;

    // With the recovery key a new device can check it, and asks nothing.
    let tablet = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    tablet.run("account.login", sign_in).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let unlock = json!({ "recovery_key": recovery });
    tablet.run("trust.unlock_recovery", unlock).await;
    tablet
        .until("the list", "people.blocked", json!({}), |said| {
            said["people"] == json!([bob_id])
        })
        .await;
    let state = tablet.run("app.state", json!({})).await;
    assert_eq!(state["blocked_before"], json!([]));
    let before = on_the_server(&hand, &[&bob_id]).await;
    is_gone(&tablet).await;

    let phone = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    phone.run("account.login", sign_in).await;
    phone
        .run("trust.start_over", json!({ "password": PASSWORD }))
        .await;
    phone.run("trust.create_recovery", json!({})).await;
    phone
        .until("the question", "app.state", json!({}), |state| {
            state["blocked_before"] == json!([bob_id])
        })
        .await;
    assert_eq!(on_the_server(&hand, &[&bob_id]).await, before);
    // Nobody can check either whether she wanted others to see what she has read. Then rather not.
    phone
        .until("her choice", "account.receipts", json!({}), |answer| {
            answer["on"] == false
        })
        .await;
    let keep = json!({ "shown": [bob_id], "people": [bob_id] });
    phone.run("people.keep_blocked", keep).await;
    has_blocked(&phone, &[&bob_id]).await;
    let state = phone.run("app.state", json!({})).await;
    assert_eq!(state["blocked_before"], json!([]));
    let start = Instant::now();
    while on_the_server(&hand, &[&bob_id]).await == before {
        assert!(start.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The server puts a chat into the archive and mutes it, so that nobody hears of it any more. Only the user can,
/// and then it's so on all their devices.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_mutes_no_chat() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let hand = ByHand::new(&server, &alice_id).await;
    let tag = format!("user/{}/rooms/{room}/tags/u.nacre.archived", hand.user);
    hand.ask("PUT", &tag, json!({})).await;
    let mute = json!({
        "actions": [],
        "conditions": [{ "kind": "event_match", "key": "room_id", "pattern": room }],
    });
    let rule = format!("pushrules/global/override/{room}");
    hand.ask("PUT", &rule, mute).await;
    let is = |list: &Value, muted: bool, archived: bool| {
        let all = list["rooms"].as_array().unwrap();
        all.iter()
            .any(|one| one["id"] == *room && one["muted"] == muted && one["archived"] == archived)
    };
    bob.run("timeline.send", json!({ "room": room, "text": "Hello" }))
        .await;
    alice.sees(&room, "Hello").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let list = alice.run("rooms.list", json!({})).await;
    assert!(is(&list, false, false), "{list:#}");

    let laptop = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    for what in ["rooms.mute", "rooms.archive"] {
        alice.run(what, json!({ "room": room, "on": true })).await;
    }
    laptop
        .until("a quiet chat", "rooms.list", json!({}), |list| {
            is(list, true, true)
        })
        .await;
    laptop
        .run("rooms.mute", json!({ "room": room, "on": false }))
        .await;
    alice
        .until("a chat that's heard", "rooms.list", json!({}), |list| {
            is(list, false, true)
        })
        .await;
}

/// Her laptop has an app from before the lists, and only the rules say what is muted there. She signs in on a phone.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_leaves_the_rules_of_the_others() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    alice.run("account.logout", json!({})).await;
    let hand = ByHand::new(&server, &alice_id).await;
    let mute = json!({
        "actions": [],
        "conditions": [{ "kind": "event_match", "key": "room_id", "pattern": room }],
    });
    let rule = format!("pushrules/global/override/{room}");
    hand.ask("PUT", &rule, mute).await;
    let phone = Device::new().await;
    let sign_in = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    phone.run("account.login", sign_in).await;
    tokio::time::sleep(Duration::from_secs(40)).await;
    let there = hand.ask("GET", &rule, json!(null)).await;
    assert_eq!(there["rule_id"], json!(room), "{there:#}");
    let list = phone.run("rooms.list", json!({})).await;
    assert_eq!(list["rooms"][0]["muted"], true, "{list:#}");
}

/// The app can't look at what she signed right now, and the server's own list says something else.
#[tokio::test(flavor = "multi_thread")]
async fn the_servers_list_counts_at_no_time() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = chat(&alice, &bob, &bob_id).await;
    let hand = ByHand::new(&server, &alice_id).await;
    on_the_server(&hand, &[]).await;
    line.set(|request| {
        let is_list = request.contains("/account_data/m.ignored_user_list");
        is_list.then(|| (502, json!({})))
    });
    put(&hand, &json!({ "ignored_users": { &bob_id: {} } })).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    has_blocked(&alice, &[]).await;
    let send = json!({ "room": room, "text": "I didn't block you" });
    alice.run("timeline.send", send).await;
    bob.sees(&room, "I didn't block you").await;
}

/// The server leaves out what somebody does as long as it takes them for blocked, and it can hear
/// late that they aren't any more. What they deleted meanwhile would stay here for good.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_deleted_goes_also_when_the_server_hears_late_who_isnt_blocked() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) = tokio::join!(
        register(&between.address, "alice"),
        register(&server, "bob")
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let send = json!({ "room": room, "text": "Too much" });
    bob.run("timeline.send", send).await;
    let event = alice.sees(&room, "Too much").await["event"].clone();
    let hand = ByHand::new(&server, &alice_id).await;
    on_the_server(&hand, &[]).await;
    let block = |on: bool| json!({ "user": bob_id, "on": on });
    alice.run("people.block", block(true)).await;
    on_the_server(&hand, &[&bob_id]).await;
    bob.run("timeline.delete", json!({ "room": room, "event": event }))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    let is_list = |what: &str| what.starts_with("PUT") && what.contains("m.ignored_user_list");
    let later = json!({ "errcode": "M_UNKNOWN", "error": "Later" });
    between.set(move |what| is_list(what).then(|| (502, later.clone())));
    alice.run("people.block", block(false)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    between.set(|_| None);
    // It tries again by itself, or as soon as there is anything to say about anybody.
    let carol = json!({ "user": "@carol:pqc.localhost", "on": true });
    alice.run("people.block", carol).await;
    on_the_server(&hand, &["@carol:pqc.localhost"]).await;
    alice
        .messages(&room, "the deletion", |items| {
            items.iter().any(|item| item["kind"] == "deleted")
        })
        .await;
}

/// The phone accepted it long since, while the laptop was away. The invitation is still there when the laptop hears that
/// whoever sent it is blocked, and that's no reason to leave the group.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_stays_that_another_device_got_into_through_somebody_blocked() {
    let Some(server) = server() else { return };
    let ((phone, alice_id, recovery), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let to_laptop = Liar::new(&server).await;
    let laptop = Device::new().await;
    let address = &to_laptop.address;
    let sign_in = json!({ "server": address, "username": alice_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let people = json!({ "name": "Crew", "people": [alice_id] });
    let room = bob.run("rooms.start_group", people).await["room"].clone();
    let is = |room: &Value, invited: bool| {
        let room = room.clone();
        move |list: &Value| {
            let mut all = list["rooms"].as_array().unwrap().iter();
            all.any(|one| one["id"] == room && one["invited"] == invited)
        }
    };
    let list = "rooms.list";
    for device in [&phone, &laptop] {
        let invited = is(&room, true);
        device
            .until("the invitation", list, json!({}), invited)
            .await;
    }
    // Nothing more of it gets to the laptop.
    let is_slow = Arc::new(AtomicBool::new(true));
    let (slow, id) = (is_slow.clone(), room.as_str().unwrap().to_owned());
    to_laptop.tell(move |_, answer| {
        if slow.load(Ordering::Relaxed)
            && let Some(rooms) = answer["rooms"].as_object_mut()
        {
            rooms.remove(&id);
        }
    });
    phone.run("rooms.accept", json!({ "room": room })).await;
    let joined = is(&room, false);
    phone.until("the group", list, json!({}), &joined).await;
    let block = json!({ "user": bob_id, "on": true });
    laptop.run("people.block", block).await;
    has_blocked(&phone, &[&bob_id]).await;
    laptop.until("the group", list, json!({}), &joined).await;
    is_slow.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(5)).await;
    for device in [&phone, &laptop] {
        let now = device.run(list, json!({})).await;
        assert!(joined(&now), "it's gone: {now:#}");
    }
}
