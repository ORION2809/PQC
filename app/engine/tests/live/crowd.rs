//! How long things take in a large group. It takes minutes, so only who asks for it gets it:
//! `cargo test --test live -- --ignored a_crowd`, with the number of people in `NACRE_CROWD`.

use std::time::Instant;

use super::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, and it takes minutes"]
async fn a_crowd_says_how_long_sending_takes() {
    let Some(server) = server() else { return };
    let many: usize = std::env::var("NACRE_CROWD")
        .ok()
        .and_then(|many| many.parse().ok())
        .unwrap_or(40);
    let (alice, _, _) = register(&server, "alice").await;
    let (bob, bob_id, _) = register(&server, "bob").await;
    let mut people = vec![bob_id.clone()];
    while people.len() < many {
        let some = (0..8).map(|_| register(&server, "one"));
        let some = futures_util::future::join_all(some).await;
        people.extend(some.into_iter().map(|(_, id, _)| id));
    }
    let began = Instant::now();
    let room = alice
        .engine
        .dispatch(
            "rooms.start_group",
            json!({ "name": "Crowd", "people": people }),
        )
        .await
        .unwrap()["room"]
        .as_str()
        .unwrap()
        .to_owned();
    println!("{} people: made in {:?}", people.len(), began.elapsed());
    bob.until("the invite", "rooms.list", json!({}), |list| {
        list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["id"] == *room)
    })
    .await;
    bob.run("rooms.accept", json!({ "room": room })).await;
    bob.run("timeline.open", json!({ "room": room })).await;
    alice.run("timeline.open", json!({ "room": room })).await;
    for n in 0..8 {
        let text = format!("word {n}");
        let began = Instant::now();
        alice
            .run(
                "timeline.send",
                json!({ "room": room, "text": text, "mentions": [] }),
            )
            .await;
        let taken = began.elapsed();
        loop {
            let open = alice.run("timeline.open", json!({ "room": room })).await;
            if find(open["items"].as_array().unwrap(), &text).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        println!(
            "{text}: taken over in {taken:?}, sent in {:?}",
            began.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let began = Instant::now();
    bob.sees(&room, "word 7").await;
    println!(
        "the other one has the last after {:?} more",
        began.elapsed()
    );
    let began = Instant::now();
    let strangers = alice.run("rooms.strangers", json!({ "room": room })).await;
    println!("who is a stranger: {:?} {strangers}", began.elapsed());
    let began = Instant::now();
    alice.run("rooms.info", json!({ "room": room })).await;
    println!("the details: {:?}", began.elapsed());
    let began = Instant::now();
    let alice = alice.starts_again().await;
    println!("opened again: {:?}", began.elapsed());
    let began = Instant::now();
    alice.run("timeline.open", json!({ "room": room })).await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "after that", "mentions": [] }),
        )
        .await;
    alice.sees(&room, "after that").await;
    bob.sees(&room, "after that").await;
    println!("the first after that is there after {:?}", began.elapsed());
}
