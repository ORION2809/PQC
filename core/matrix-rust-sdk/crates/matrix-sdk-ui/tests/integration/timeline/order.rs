//! Whatever way the events of a busy room come in, an open timeline shows them
//! in the order of the server.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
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
use matrix_sdk_test::{TestRoom, async_test};
use matrix_sdk_ui::{Timeline, timeline::RoomExt as _};
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId,
    events::room::message::RoomMessageEventContent,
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

fn id(index: usize) -> OwnedEventId {
    EventId::parse(format!("$e{index:03}")).unwrap()
}

/// The sync that the app has: a position that the server gives out, answers
/// that get lost, and a disk that is full for a moment.
async fn one_busy_day(seed: u64) -> (Vec<String>, bool) {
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
    let mut looks = None::<Timeline>;
    let mut wrong = false;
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
                let Some(room) = client.get_room(room_id.into()) else { continue };
                if looks.is_none() {
                    said.push("opened".to_owned());
                    looks = room.timeline().await.ok();
                }
                let Some(timeline) = &looks else { continue };
                all.lock().unwrap().lose = (dice.below(5) == 0) as usize;
                let right = timeline.paginate_backwards(20).await.is_ok();
                all.lock().unwrap().lose = 0;
                said.push(format!("older, came {right}"));
                if dice.below(6) == 0 {
                    said.push("closed".to_owned());
                    looks = None;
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
        let Some(timeline) = &looks else { continue };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let now: Vec<_> = timeline
            .items()
            .await
            .iter()
            .filter_map(|item| item.as_event())
            .filter(|item| !item.is_local_echo())
            .filter_map(|item| Some(item.event_id()?.to_owned()))
            .filter(|event_id| !late.contains(event_id))
            .collect();
        if !now.is_sorted() && !wrong {
            wrong = true;
            let now: Vec<_> = now.iter().map(|id| id.as_str()).collect();
            said.push(format!("!! {}", now.join(" ")));
        }
    }
    (said, wrong)
}

#[async_test]
async fn test_a_busy_day_is_shown_in_the_order_of_the_server() {
    // More of them: SEEDS=1-500
    let seeds = std::env::var("SEEDS").ok().and_then(|all| {
        let (from, to) = all.split_once('-')?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    let mut wrong = 0;
    for seed in seeds.unwrap_or(1..8) {
        let (said, is_wrong) = one_busy_day(seed).await;
        if is_wrong {
            wrong += 1;
            println!("seed {seed}\n  {}", said.join("\n  "));
        }
    }
    assert_eq!(wrong, 0, "days with another order");
}
