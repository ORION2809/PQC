//! The server holds a message with a call key back and passes it on when it likes.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;

use crate::{Device, Duration, forger::Liar, group, register, server};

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

/// Needs `NACRE_CALL_SERVICE` as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_was_held_back_opens_nothing() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&liar.address, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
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
    post.lock().unwrap().gives.push(held[0].clone());
    let came = keys(&mut heard, &bobs, 4).await;
    assert!(came.is_empty(), "the old key is back: {came:?}");

    // The same call, and Alice is there once more.
    alice.run("calls.leave", json!({})).await;
    post.lock().unwrap().holds = true;
    alice.run("calls.join", join.clone()).await;
    both(&alice).await;
    post.lock().unwrap().gives.push(held[1].clone());
    let came = keys(&mut heard, &bobs, 4).await;
    assert!(came.is_empty(), "an old call plays: {came:?}");
    post.lock().unwrap().holds = false;
    alice.run("calls.ask_key", ask).await;
    assert_eq!(keys(&mut heard, &bobs, 3).await.len(), 1);
}
