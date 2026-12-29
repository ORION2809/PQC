//! Whatever way the events of a busy room come in, they end up in the order of
//! the server, and none is missing.

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use matrix_sdk::{
    send_queue::RoomSendQueueUpdate, store::StoreConfig, test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_test::{JoinedRoomBuilder, TestRoom, async_test, event_factory::EventFactory};
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, UInt,
    events::room::message::RoomMessageEventContent, user_id,
};
use serde_json::{Value, json};
use wiremock::{
    Mock, Request, ResponseTemplate,
    matchers::{method, path_regex},
};

/// Always the same numbers for the same seed.
struct Dice(AtomicU64);

impl Dice {
    fn below(&self, end: u64) -> u64 {
        let mut now = self.0.load(Ordering::SeqCst);
        now ^= now << 13;
        now ^= now >> 7;
        now ^= now << 17;
        self.0.store(now, Ordering::SeqCst);
        (now >> 11) % end
    }
}

/// What the server has.
#[derive(Default)]
struct Written {
    /// When it got each event.
    times: Mutex<Vec<MilliSecondsSinceUnixEpoch>>,
    /// The numbers of our own messages.
    ours: Mutex<BTreeSet<usize>>,
}

impl Written {
    /// Some more events. Says how many there are now.
    fn more(&self, count: usize) -> usize {
        let mut times = self.times.lock().unwrap();
        for _ in 0..count {
            times.push(MilliSecondsSinceUnixEpoch::now());
        }
        times.len()
    }
}

fn id(index: usize) -> OwnedEventId {
    EventId::parse(format!("$e{index:03}")).unwrap()
}

fn event(index: usize, all: &Written) -> Value {
    let us = user_id!("@example:localhost");
    let alice = user_id!("@alice:localhost");
    let sender = if all.ours.lock().unwrap().contains(&index) { us } else { alice };
    let sent = all.times.lock().unwrap()[index];
    let factory = EventFactory::new().room(TestRoom::Default).sender(sender);
    let raw = factory
        .text_msg(format!("{index}"))
        .event_id(&id(index))
        .server_ts(sent)
        .into_raw_timeline();
    serde_json::from_str(raw.json().get()).unwrap()
}

/// What happened, and the order in the end.
async fn one_round(seed: u64) -> (Vec<String>, Vec<String>, usize, bool) {
    let dice = Arc::new(Dice(AtomicU64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)));
    let mut said = Vec::new();
    let server = MatrixMockServer::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = matrix_sdk::SqliteEventCacheStore::open(folder.path(), None).await.unwrap();
    let failing = Arc::new(AtomicUsize::new(0));

    // Signing new keys at every sync would take most of the time.
    Mock::given(method("POST"))
        .and(path_regex(r"/keys/upload$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "one_time_key_counts": { "signed_curve25519": 50 } })),
        )
        .mount(server.server())
        .await;

    // Our own messages get their place when the server has them.
    server.mock_room_state_encryption().plain().mount().await;
    let all = Arc::new(Written::default());
    let server_side = all.clone();
    Mock::given(method("PUT"))
        .and(path_regex(r"/rooms/.*/send/.*"))
        .respond_with(move |_: &Request| {
            let at = server_side.more(1) - 1;
            server_side.ours.lock().unwrap().insert(at);
            ResponseTemplate::new(200).set_body_json(json!({ "event_id": id(at) }))
        })
        .mount(server.server())
        .await;

    // A token says before which event it stands.
    let (answers, fails) = (dice.clone(), failing.clone());
    let server_side = all.clone();
    Mock::given(method("GET"))
        .and(path_regex(r"/rooms/.*/messages$"))
        .respond_with(move |request: &Request| {
            if fails.load(Ordering::SeqCst) > 0 {
                fails.fetch_sub(1, Ordering::SeqCst);
                return ResponseTemplate::new(404)
                    .set_body_json(json!({ "errcode": "M_NOT_FOUND" }));
            }
            // Without a token it's from the newest one on.
            let from = request.url.query_pairs().find(|(key, _)| key == "from");
            let from = from.map_or(server_side.more(0), |(_, from)| from[1..].parse().unwrap());
            let count = [3, 7, 20][answers.below(3) as usize].min(from);
            let chunk: Vec<_> =
                (from - count..from).rev().map(|index| event(index, &server_side)).collect();
            let mut body = json!({ "chunk": chunk, "start": format!("t{from}") });
            if from > count {
                body["end"] = json!(format!("t{}", from - count));
            }
            ResponseTemplate::new(200)
                .set_body_json(body)
                .set_delay(Duration::from_millis(answers.below(12)))
        })
        .mount(server.server())
        .await;

    let open = async || {
        let config = StoreConfig::new(CrossProcessLockConfig::SingleProcess)
            .event_cache_store(store.clone());
        server.client_builder().on_builder(|builder| builder.store_config(config)).build().await
    };
    let mut client = open().await;
    let (mut written, mut heard) = (0, 0);
    let mut wrong = false;

    let sync = async |client: &matrix_sdk::Client,
                      written: usize,
                      heard: usize,
                      limit: usize,
                      wide: bool| {
        let first = if wide {
            written.saturating_sub(limit)
        } else {
            written.saturating_sub(limit).max(heard)
        };
        let mut room =
            JoinedRoomBuilder::new(TestRoom::Default).set_timeline_prev_batch(format!("t{first}"));
        if first > heard || wide {
            room = room.set_timeline_limited();
        }
        let events = (first..written).map(|index| {
            serde_json::value::to_raw_value(&event(index, &all))
                .map(ruma::serde::Raw::from_json)
                .unwrap()
        });
        room = room.add_timeline_bulk(events.collect::<Vec<_>>());
        server.sync_room(client, room).await;
    };

    for _ in 0..14 {
        written = all.more(1 + dice.below(9) as usize);
        let limit = [1, 1, 5, 20][dice.below(4) as usize];
        let wide = dice.below(4) == 0;
        let (mut cache, _handles) = {
            sync_first(&client, &server).await;
            client.event_cache().unwrap().room(TestRoom::Default.into()).await.unwrap()
        };
        if dice.below(3) == 0 {
            // Others wrote something that we haven't heard of yet.
            for _ in 0..1 + dice.below(2) {
                let before = written;
                said.push(format!("our own message is {written}"));
                tokio::time::sleep(Duration::from_millis(2)).await;
                let room = client.get_room(TestRoom::Default.into()).unwrap();
                let (_, mut news) = room.send_queue().subscribe().await.unwrap();
                room.send_queue()
                    .send(RoomMessageEventContent::text_plain(format!("{written}")).into())
                    .await
                    .unwrap();
                while !matches!(news.recv().await.unwrap(), RoomSendQueueUpdate::SentEvent { .. }) {
                }
                // The event cache gets it at about the same time, unless it's empty.
                for _ in 0..50 {
                    if cache.find_event(&id(written)).await.unwrap().is_some() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                if dice.below(2) == 0 {
                    let _ = cache.pagination().run_backwards_once(20).await;
                    said.push("older".to_owned());
                }
                written = all.more(dice.below(3) as usize);
                if dice.below(3) == 0 {
                    // The server made this answer before it had our message.
                    said.push(format!("late sync to {before}, limit {limit}, wide {wide}"));
                    sync(&client, before, heard, limit, wide).await;
                    heard = heard.max(before);
                }
            }
            if dice.below(4) == 0 {
                said.push("started again".to_owned());
                drop(cache);
                client = open().await;
                sync_first(&client, &server).await;
                cache =
                    client.event_cache().unwrap().room(TestRoom::Default.into()).await.unwrap().0;
            }
        }
        match dice.below(4) {
            // Older messages are asked for while new ones come.
            0 => {
                said.push(format!("older while sync to {written}, limit {limit}, wide {wide}"));
                let pagination = cache.pagination();
                let (answer, ()) = tokio::join!(pagination.run_backwards_once(20), async {
                    tokio::time::sleep(Duration::from_millis(dice.below(12))).await;
                    sync(&client, written, heard, limit, wide).await;
                });
                drop(answer);
            }
            1 => {
                said.push(format!("sync to {written}, limit {limit}, wide {wide}, older"));
                sync(&client, written, heard, limit, wide).await;
                failing.store((dice.below(3) == 0) as usize, Ordering::SeqCst);
                let _ = cache.pagination().run_backwards_once(20).await;
                failing.store(0, Ordering::SeqCst);
            }
            2 => {
                said.push(format!(
                    "sync to {written}, limit {limit}, wide {wide}, two times older"
                ));
                sync(&client, written, heard, limit, wide).await;
                let _ = cache.pagination().run_backwards_once(20).await;
                let _ = cache.pagination().run_backwards_once(20).await;
            }
            _ => {
                said.push(format!("sync to {written}, limit {limit}, wide {wide}"));
                sync(&client, written, heard, limit, wide).await;
            }
        }
        heard = written;
        // Whoever opens the chat now sees it in the right order too.
        let (events, _) = cache.subscribe().await.unwrap();
        let now: Vec<_> = events.iter().map(|event| event.event_id().unwrap()).collect();
        if !now.is_sorted() {
            said.push(format!("!! {now:?}"));
            wrong = true;
        }
        drop(cache);
        if dice.below(6) == 0 {
            said.push("started again".to_owned());
            client = open().await;
        }
    }

    sync_first(&client, &server).await;
    let (cache, _handles) =
        client.event_cache().unwrap().room(TestRoom::Default.into()).await.unwrap();
    for _ in 0..80 {
        if cache.pagination().run_backwards_once(20).await.unwrap().reached_start {
            break;
        }
    }
    let (events, _) = cache.subscribe().await.unwrap();
    let order =
        events.iter().map(|event| event.event_id().unwrap().as_str()[2..].to_owned()).collect();
    (said, order, written, wrong)
}

/// A client knows a room from its first sync on.
async fn sync_first(client: &matrix_sdk::Client, server: &MatrixMockServer) {
    if client.get_room(TestRoom::Default.into()).is_none() {
        server.sync_joined_room(client, TestRoom::Default).await;
    }
}

#[async_test]
async fn test_events_end_up_in_the_order_of_the_server() {
    // More of them: SEEDS=1-500
    let seeds = std::env::var("SEEDS").ok().and_then(|all| {
        let (from, to) = all.split_once('-')?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    let mut wrong = 0;
    for seed in seeds.unwrap_or(1..5) {
        let (said, order, written, on_the_way) = one_round(seed).await;
        let right: Vec<_> = (0..written).map(|index| format!("{index:03}")).collect();
        if order != right || on_the_way {
            wrong += 1;
            println!("seed {seed}\n  {}\n  {}", said.join("\n  "), order.join(" "));
        }
    }
    assert_eq!(wrong, 0, "rounds with another order");
}
