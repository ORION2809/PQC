//! Whom somebody blocked is kept by the server, which could write anything there.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Between, ByHand, Device, PASSWORD, chat, register, server};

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
