//! How long messages stay is a setting that the server can write.

use serde_json::{Value, json};

use super::{Between, Device, chat, forger::Liar, group, register, server};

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

    let invite = json!({ "room": room, "user": carol_id });
    alice.run("rooms.invite", invite).await;
    super::people::comes(&carol, &room).await;
    // Bob knows it, but he's no admin.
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
