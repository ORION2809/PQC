//! The server holds a message with a call key back and passes it on when it likes.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;

use crate::{Between, ByHand, Device, Duration, forger::Liar, group, register, server};

/// What the server does with the encrypted messages from one person to a device.
#[derive(Default)]
struct Post {
    holds: bool,
    held: Vec<Value>,
    gives: Vec<Value>,
}

fn holds(liar: &Liar, from: &str) -> Arc<Mutex<Post>> {
    let post: Arc<Mutex<Post>> = Arc::default();
    let (now, from) = (post.clone(), from.to_owned());
    liar.tell(move |path, answer| {
        let part = &mut answer["extensions"]["to_device"];
        if !path.contains("/sync") || !part["next_batch"].is_string() {
            return;
        }
        let mut post = now.lock().unwrap();
        if part["events"].is_null() {
            part["events"] = json!([]);
        }
        let all = part["events"].as_array_mut().unwrap();
        if post.holds {
            let is_theirs = |one: &mut Value| one["sender"] == *from;
            post.held.extend(all.extract_if(.., is_theirs));
        }
        all.append(&mut post.gives);
    });
    post
}

/// The numbers of the keys that came from this device, in this time.
async fn keys(events: &mut Receiver<nacre_engine::Event>, from: &Value, within: u64) -> Vec<Value> {
    let mut all = Vec::new();
    let end = tokio::time::sleep(Duration::from_secs(within));
    tokio::pin!(end);
    loop {
        tokio::select! {
            () = &mut end => return all,
            event = events.recv() => {
                let Ok(event) = event else { continue };
                if event.event == "calls.key" && event.data["identity"] == *from {
                    all.push(event.data["index"].clone());
                }
            }
        }
    }
}

/// The server answers when there's something new, and hands out what it kept with that.
async fn hands_out(post: &Mutex<Post>, one: Value, by: &ByHand, to: &str) {
    post.lock().unwrap().gives.push(one);
    for id in 0..20 {
        let path = format!("sendToDevice/m.dummy/{id}{:p}{}", post, to.len());
        let messages = json!({ "messages": { to: { "*": {} } } });
        by.ask("PUT", &path, messages).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        if post.lock().unwrap().gives.is_empty() {
            return;
        }
    }
    panic!("the app never got it");
}

/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_was_held_back_opens_nothing() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&liar.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let hand = ByHand::new(&server, &carol_id).await;
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let join = json!({ "room": room });
    let both = async |who: &Device| {
        who.until("both", "calls.members", join.clone(), |call| {
            call["members"].as_array().unwrap().len() == 2
        })
        .await;
    };
    alice.run("calls.join", join.clone()).await;
    bob.until("the call", "calls.members", join.clone(), |call| {
        call["members"].as_array().unwrap().len() == 1
    })
    .await;

    // The first two messages with Bob's key don't arrive, and the third one does.
    let post = holds(&liar, &bob_id);
    post.lock().unwrap().holds = true;
    let bobs = bob.run("calls.join", join.clone()).await["identity"].clone();
    both(&alice).await;
    let mut heard = alice.engine.events();
    assert!(keys(&mut heard, &bobs, 2).await.is_empty());
    let ask = json!({ "identity": bobs });
    alice.run("calls.ask_key", ask.clone()).await;
    assert!(keys(&mut heard, &bobs, 2).await.is_empty());
    post.lock().unwrap().holds = false;
    alice.run("calls.ask_key", ask.clone()).await;
    assert_eq!(keys(&mut heard, &bobs, 3).await, [0]);
    let held = std::mem::take(&mut post.lock().unwrap().held);
    assert_eq!(held.len(), 2, "{held:#?}");

    // Somebody was there and left. Bob has a new key for that.
    carol.run("calls.join", join.clone()).await;
    keys(&mut heard, &bobs, 3).await;
    carol.run("calls.leave", json!({})).await;
    keys(&mut heard, &bobs, 3).await;
    hands_out(&post, held[0].clone(), &hand, &alice_id).await;
    let came = keys(&mut heard, &bobs, 4).await;
    assert!(came.is_empty(), "the old key is back: {came:?}");

    // The same call, and Alice is there once more.
    alice.run("calls.leave", json!({})).await;
    post.lock().unwrap().holds = true;
    alice.run("calls.join", join.clone()).await;
    both(&alice).await;
    hands_out(&post, held[1].clone(), &hand, &alice_id).await;
    let came = keys(&mut heard, &bobs, 4).await;
    assert!(came.is_empty(), "an old call plays: {came:?}");
    post.lock().unwrap().holds = false;
    alice.run("calls.ask_key", ask).await;
    assert_eq!(keys(&mut heard, &bobs, 3).await.len(), 1);
}

/// Alice leaves the call and comes again, and the server keeps both from Bob. What he said before that could be
/// played to her as if he said it now, if she got the same key once more.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_again_gets_a_new_key_whatever_the_server_says() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&liar.address, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let join = json!({ "room": room });
    let both = async |who: &Device| {
        who.until("both", "calls.members", join.clone(), |call| {
            call["members"].as_array().unwrap().len() == 2
        })
        .await;
    };
    let mut heard = alice.engine.events();
    alice.run("calls.join", join.clone()).await;
    let bobs = bob.run("calls.join", join.clone()).await["identity"].clone();
    both(&alice).await;
    both(&bob).await;
    let first = keys(&mut heard, &bobs, 4).await;
    assert!(!first.is_empty());

    liar.tell(|_, answer| {
        fn hide(answer: &mut Value) {
            match answer {
                Value::Array(all) => {
                    let kind = |one: &Value| one["type"].as_str().unwrap_or_default().to_owned();
                    all.retain(|one| !kind(one).contains("call.member"));
                    all.iter_mut().for_each(hide);
                }
                Value::Object(all) => all.values_mut().for_each(hide),
                _ => (),
            }
        }
        hide(answer);
    });
    alice.run("calls.leave", json!({})).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    alice.run("calls.join", join.clone()).await;
    both(&alice).await;
    assert!(keys(&mut heard, &bobs, 2).await.is_empty());
    let ask = json!({ "identity": bobs });
    alice.run("calls.ask_key", ask.clone()).await;
    let new = keys(&mut heard, &bobs, 5).await;
    assert_eq!(new.len(), 1, "{new:?}");
    assert_ne!(first.last(), new.first(), "it's the one from before");
    // Asking for the same visit again brings the same one.
    alice.run("calls.ask_key", ask).await;
    assert_eq!(keys(&mut heard, &bobs, 3).await, new);
}

/// Alice takes Bob out of the chat in the middle of a call. The server answers that, and then nothing more that
/// has to do with keys. What she says after that isn't for him all the same.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_taken_out_hears_nothing_more_whatever_the_server_answers() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&line.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    let room = group(&alice, &[(&bob, &bob_id), (&carol, &carol_id)]).await;
    let join = json!({ "room": room });
    let mut heard = alice.engine.events();
    let own = alice.run("calls.join", join.clone()).await["identity"].clone();
    for one in [&bob, &carol] {
        one.run("calls.join", join.clone()).await;
    }
    alice
        .until("all three", "calls.members", join.clone(), |call| {
            call["members"].as_array().unwrap().len() == 3
        })
        .await;
    let before = keys(&mut heard, &own, 8).await;
    line.set(|request| {
        let later =
            json!({ "errcode": "M_LIMIT_EXCEEDED", "error": "", "retry_after_ms": 86_400_000 });
        let is_for_keys = ["/sendToDevice/", "/keys/", "/members"];
        let is_for_keys = is_for_keys.iter().any(|part| request.contains(part));
        is_for_keys.then_some((429, later))
    });
    let remove = json!({ "room": room, "user": bob_id });
    let (_, new) = tokio::join!(alice.run("rooms.remove", remove), keys(&mut heard, &own, 9));
    assert!(!new.is_empty(), "she goes on with the key that Bob has");
    assert_ne!(new.last(), before.last());
}

/// Everyone goes to another call that began at the same moment, or somebody answers. If nobody is there any
/// more, this person hasn't called anybody.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_is_over_rings_nobody() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let mut heard = bob.engine.events();
    let join = json!({ "room": room, "call": "over", "rings": false });
    let joined = alice.engine.dispatch("calls.join", join).await;
    assert_eq!(joined.unwrap_err().code, "call_over");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut all = std::iter::from_fn(|| heard.try_recv().ok());
    assert!(all.all(|event| event.event != "calls.ringing"));
}

/// Whoever runs Alice's network lets only the call through. Somebody can have been taken out of the chat since, and
/// she'd never hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_without_its_chat_goes_on_with_another_key() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    // In place of five minutes. SAFETY: the tests run one after the other.
    unsafe { std::env::set_var("NACRE_CUT_OFF", "3000") };
    let line = Between::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    let room = group(&alice, &[(&bob, &bob_id)]).await;
    let join = json!({ "room": room });
    let (mut heard, mut by_bob) = (alice.engine.events(), bob.engine.events());
    let own = alice.run("calls.join", join.clone()).await["identity"].clone();
    bob.run("calls.join", join.clone()).await;
    alice
        .until("both", "calls.members", join.clone(), |call| {
            call["members"].as_array().unwrap().len() == 2
        })
        .await;
    let before = keys(&mut heard, &own, 8).await;
    keys(&mut by_bob, &own, 1).await;
    line.set(|_| Some((502, json!({}))));
    let new = keys(&mut heard, &own, 25).await;
    assert!(!new.is_empty(), "she goes on with the key that Bob has");
    assert_ne!(new.last(), before.last());
    line.set(|_| None);
    let came = keys(&mut by_bob, &own, 30).await;
    unsafe { std::env::remove_var("NACRE_CUT_OFF") };
    assert!(!came.is_empty(), "Bob hears her again");
}
