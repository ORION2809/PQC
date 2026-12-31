//! Whatever way the events of a busy room come in, they end up in the order of
//! the server, and none is missing.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    SlidingSyncList, send_queue::RoomSendQueueUpdate, store::StoreConfig,
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_base::event_cache::store::ControlledMemoryStore;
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
    /// Which one each of our requests made. A second try makes no second one.
    requests: Mutex<BTreeMap<String, usize>>,
    /// Our requests get no answer now, though the server has them.
    unanswered: AtomicBool,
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
    matrix_sdk::server_clock::is_the_same_for_tests();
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
        .respond_with(move |request: &Request| {
            let mut requests = server_side.requests.lock().unwrap();
            let at = *requests.entry(request.url.path().to_owned()).or_insert_with(|| {
                let at = server_side.more(1) - 1;
                server_side.ours.lock().unwrap().insert(at);
                at
            });
            if server_side.unanswered.load(Ordering::SeqCst) {
                return ResponseTemplate::new(502);
            }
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
    // Our own message that got to the server, and whose answer didn't get back.
    let mut unsure = None;
    let mut late = BTreeSet::new();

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
        if unsure.is_some() && dice.below(2) == 0 {
            said.push("its second try".to_owned());
            let room = client.get_room(TestRoom::Default.into()).unwrap();
            let (_, mut news) = room.send_queue().subscribe().await.unwrap();
            client.send_queue().set_enabled(true).await;
            while !matches!(news.recv().await.unwrap(), RoomSendQueueUpdate::SentEvent { .. }) {}
            tokio::time::sleep(Duration::from_millis(3)).await;
            unsure = None;
        }
        if unsure.is_none() && dice.below(5) == 0 {
            said.push(format!("our own message is {written}, without an answer"));
            tokio::time::sleep(Duration::from_millis(2)).await;
            all.unanswered.store(true, Ordering::SeqCst);
            let room = client.get_room(TestRoom::Default.into()).unwrap();
            let (_, mut news) = room.send_queue().subscribe().await.unwrap();
            room.send_queue()
                .send(RoomMessageEventContent::text_plain(format!("{written}")).into())
                .await
                .unwrap();
            while !matches!(news.recv().await.unwrap(), RoomSendQueueUpdate::SendError { .. }) {}
            all.unanswered.store(false, Ordering::SeqCst);
            unsure = Some(id(written));
            late.insert(id(written));
            written = all.more(dice.below(9) as usize);
        }
        if unsure.is_none() && dice.below(3) == 0 {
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
                unsure = None;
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
        // Nobody knows the place of one whose answer came late, until the gap before it is filled.
        if !now.iter().filter(|event_id| !late.contains(**event_id)).is_sorted() {
            said.push(format!("!! {now:?}"));
            wrong = true;
        }
        drop(cache);
        if dice.below(6) == 0 {
            said.push("started again".to_owned());
            client = open().await;
            unsure = None;
        }
    }

    sync_first(&client, &server).await;
    let (cache, _handles) =
        client.event_cache().unwrap().room(TestRoom::Default.into()).await.unwrap();
    for _ in 0..80 {
        if cache.pagination().run_backwards_once(20).await.is_ok_and(|one| one.reached_start) {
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

/// The sync that the app has: a position that the server gives out, answers
/// that get lost, and a disk that is full for a moment.
async fn one_busy_day(seed: u64) -> (Vec<String>, Vec<String>, Vec<String>) {
    matrix_sdk::server_clock::is_the_same_for_tests();
    let dice = Arc::new(Dice(AtomicU64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)));
    let mut said = Vec::new();
    let server = MatrixMockServer::new().await;
    let store = ControlledMemoryStore::new();
    let room_id = TestRoom::Default;

    #[derive(Default)]
    struct Server {
        /// Each event as the server has it, in its order.
        events: Vec<Value>,
        requests: BTreeMap<String, usize>,
        /// How many events there were at each position.
        positions: Vec<usize>,
        /// Lose this many answers, before or after the server has done it.
        lose: usize,
        limit: usize,
    }
    impl Server {
        fn add(&mut self, sender: &str, content: Value) -> usize {
            let at = self.events.len();
            self.events.push(json!({
                "type": "m.room.message", "sender": sender, "content": content, "event_id": id(at),
                "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
            }));
            at
        }
        fn is_lost(&mut self) -> bool {
            let lost = self.lose > 0;
            self.lose = self.lose.saturating_sub(1);
            lost
        }
    }
    let all = Arc::new(Mutex::new(Server { limit: 20, ..Default::default() }));

    Mock::given(method("POST"))
        .and(path_regex(r"/keys/upload$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "one_time_key_counts": { "signed_curve25519": 50 } })),
        )
        .mount(server.server())
        .await;
    server.mock_room_state_encryption().plain().mount().await;
    let there = all.clone();
    Mock::given(method("PUT"))
        .and(path_regex(r"/rooms/.*/send/.*"))
        .respond_with(move |request: &Request| {
            let mut there = there.lock().unwrap();
            let which = request.url.path().to_owned();
            let at = match there.requests.get(&which) {
                Some(at) => *at,
                None => {
                    let content = serde_json::from_slice(&request.body).unwrap();
                    let at = there.add("@example:localhost", content);
                    there.requests.insert(which, at);
                    at
                }
            };
            if there.is_lost() {
                return ResponseTemplate::new(502);
            }
            ResponseTemplate::new(200).set_body_json(json!({ "event_id": id(at) }))
        })
        .mount(server.server())
        .await;
    let (there, answers) = (all.clone(), dice.clone());
    Mock::given(method("GET"))
        .and(path_regex(r"/rooms/.*/messages$"))
        .respond_with(move |request: &Request| {
            let mut there = there.lock().unwrap();
            if there.is_lost() {
                return ResponseTemplate::new(404)
                    .set_body_json(json!({ "errcode": "M_NOT_FOUND" }));
            }
            let from = request.url.query_pairs().find(|(key, _)| key == "from");
            let from = from.map_or(there.events.len(), |(_, from)| from[1..].parse().unwrap());
            let count = [3, 7, 20][answers.below(3) as usize].min(from);
            let chunk: Vec<_> = there.events[from - count..from].iter().rev().collect();
            let mut body = json!({ "chunk": chunk, "start": format!("t{from}") });
            if from > count {
                body["end"] = json!(format!("t{}", from - count));
            }
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(server.server())
        .await;
    let there = all.clone();
    Mock::given(method("POST"))
        .and(path_regex(r"/org.matrix.simplified_msc3575/sync$"))
        .respond_with(move |request: &Request| {
            let mut there = there.lock().unwrap();
            let from = request.url.query_pairs().find(|(key, _)| key == "pos");
            let heard = from.map(|(_, from)| there.positions[from.parse::<usize>().unwrap()]);
            if there.is_lost() {
                // This one isn't asked again right away, which would take long.
                return ResponseTemplate::new(404);
            }
            let count = there.events.len();
            let first = count.saturating_sub(there.limit).max(heard.unwrap_or(0));
            there.positions.push(count);
            let mut rooms = json!({});
            if heard != Some(count) {
                rooms[room_id.to_string()] = json!({
                    "initial": heard.is_none(),
                    "limited": first > heard.unwrap_or(0),
                    "prev_batch": format!("t{first}"),
                    "timeline": there.events[first..],
                });
            }
            ResponseTemplate::new(200).set_body_json(json!({
                "pos": (there.positions.len() - 1).to_string(), "lists": {}, "rooms": rooms,
            }))
        })
        .mount(server.server())
        .await;

    all.lock().unwrap().add("@alice:localhost", json!({ "msgtype": "m.text", "body": "first" }));
    let open = async || {
        let config = StoreConfig::new(CrossProcessLockConfig::SingleProcess)
            .event_cache_store(store.clone());
        let client = server
            .client_builder()
            .on_builder(|builder| builder.store_config(config))
            .build()
            .await;
        client.event_cache().unwrap();
        let sync = client
            .sliding_sync("order")
            .unwrap()
            .add_list(SlidingSyncList::builder("all"))
            .build()
            .await
            .unwrap();
        (client, sync)
    };
    async fn hear(sync: &matrix_sdk::SlidingSync) -> bool {
        let mut answers = std::pin::pin!(sync.sync());
        matches!(answers.next().await, Some(Ok(_)))
    }

    let (mut client, mut sync) = open().await;
    assert!(hear(&sync).await);
    let mut looks = None;
    let mut waits = false;
    // Nobody knows the place of one whose answer came late, until the gap before it is filled.
    let mut late = BTreeSet::new();
    let mut full = 0;
    for _ in 0..60 {
        if full > 0 {
            full -= 1;
            if full == 0 {
                said.push("there is room on the disk again".to_owned());
                store.stop_failing_writes();
            }
        }
        match dice.below(12) {
            0..=2 => {
                let count = 1 + dice.below(4);
                said.push(format!("{count} from others"));
                for _ in 0..count {
                    let body = json!({ "msgtype": "m.text", "body": "hello" });
                    all.lock().unwrap().add("@alice:localhost", body);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            3..=5 => {
                let limit = [1, 1, 5, 20][dice.below(4) as usize];
                all.lock().unwrap().limit = limit;
                let lost = dice.below(5) == 0;
                all.lock().unwrap().lose = if lost { 100 } else { 0 };
                let right = hear(&sync).await;
                all.lock().unwrap().lose = 0;
                said.push(format!("sync, limit {limit}, came {right}"));
            }
            6 | 7 => {
                let Some(room) = client.get_room(room_id.into()) else { continue };
                let lost = dice.below(4) == 0;
                let which = all.lock().unwrap().events.len();
                let queue = room.send_queue();
                let (_, mut news) = queue.subscribe().await.unwrap();
                all.lock().unwrap().lose = if lost && !waits { 100 } else { 0 };
                let words = format!("ours {which}");
                let ours = {
                    let there = all.lock().unwrap();
                    there.events.iter().rposition(|event| event["sender"] == "@example:localhost")
                };
                let content = match ours.filter(|_| dice.below(3) == 0) {
                    Some(old) => RoomMessageEventContent::text_plain(&words).make_replacement(
                        ruma::events::room::message::ReplacementMetadata::new(id(old), None),
                    ),
                    None => RoomMessageEventContent::text_plain(&words),
                };
                queue.send(content.into()).await.unwrap();
                if waits {
                    said.push("ours is tried again, and one more".to_owned());
                    client.send_queue().set_enabled(true).await;
                }
                let mut open = 1 + waits as usize;
                while open > 0 {
                    match tokio::time::timeout(Duration::from_secs(5), news.recv()).await {
                        Ok(Ok(RoomSendQueueUpdate::SentEvent { .. })) => open -= 1,
                        Ok(Ok(RoomSendQueueUpdate::SendError { .. })) => break,
                        Ok(_) => {}
                        Err(_) => panic!("seed {seed}: it wasn't sent\n{}", said.join("\n")),
                    }
                }
                waits = open > 0;
                if waits {
                    late.insert(id(which));
                }
                all.lock().unwrap().lose = 0;
                said.push(format!("ours is {which}, answer {}", !waits));
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            8 | 9 => {
                let Ok((cache, handles)) = client.event_cache().unwrap().room(room_id.into()).await
                else {
                    continue;
                };
                all.lock().unwrap().lose = (dice.below(5) == 0) as usize;
                let right = cache.pagination().run_backwards_once(20).await.is_ok();
                all.lock().unwrap().lose = 0;
                said.push(format!("older, came {right}"));
                match dice.below(3) {
                    0 => looks = None,
                    1 => looks = Some((cache.subscribe().await.ok(), handles)),
                    _ => {}
                }
            }
            10 if full == 0 && dice.below(2) == 0 => {
                full = 1 + dice.below(4);
                said.push("the disk is full".to_owned());
                store.fail_writes();
            }
            11 if dice.below(3) == 0 => {
                said.push("started again".to_owned());
                looks = None;
                waits = false;
                drop((client, sync));
                (client, sync) = open().await;
            }
            _ => {}
        }
        // Whoever looks at the chat now.
        if let Ok((cache, _handles)) = client.event_cache().unwrap().room(room_id.into()).await {
            let events = cache.events().await.unwrap();
            let now: Vec<_> = events
                .iter()
                .filter_map(|event| event.event_id())
                .filter(|event_id| !late.contains(*event_id))
                .collect();
            if !now.is_sorted() && !said.iter().any(|one| one.starts_with("!!")) {
                said.push(format!("!! {now:?}"));
            }
        }
    }
    drop(looks);
    store.stop_failing_writes();
    all.lock().unwrap().limit = 20;
    for _ in 0..3 {
        hear(&sync).await;
    }
    let (cache, _handles) = client.event_cache().unwrap().room(room_id.into()).await.unwrap();
    for _ in 0..80 {
        if cache.pagination().run_backwards_once(20).await.is_ok_and(|one| one.reached_start) {
            break;
        }
    }
    let name = |id: &EventId| id.as_str()[2..].to_owned();
    let order =
        cache.events().await.unwrap().iter().map(|event| name(event.event_id().unwrap())).collect();
    let right = (0..all.lock().unwrap().events.len()).map(|index| name(&id(index))).collect();
    (said, order, right)
}

#[async_test]
async fn test_a_busy_day_ends_in_the_order_of_the_server() {
    // More of them: SEEDS=1-500
    let seeds = std::env::var("SEEDS").ok().and_then(|all| {
        let (from, to) = all.split_once('-')?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    let mut wrong = 0;
    for seed in seeds.unwrap_or(1..8) {
        let (said, order, right) = one_busy_day(seed).await;
        if order != right || said.iter().any(|one| one.starts_with("!!")) {
            wrong += 1;
            println!("seed {seed}\n  {}\n  {}", said.join("\n  "), order.join(" "));
        }
    }
    assert_eq!(wrong, 0, "days with another order");
}
