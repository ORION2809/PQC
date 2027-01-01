//! A server that lies by chance: it leaves events out, tells them twice or in another order, in somebody else's
//! name or with a wrong time, swaps what is in them, and mixes up people's devices and keys. Three people go on
//! writing meanwhile. Whatever it does, nobody may be shown a message that its sender didn't write in that chat,
//! whoever was taken out reads nothing more, and the server never gets to see a word.
//!
//! `NACRE_TEST_SEED` says where to begin, and `NACRE_TEST_ROUNDS` how many times.

use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::{forger::Liar, *};

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % sides
    }

    fn one_in(&mut self, many: usize) -> bool {
        self.roll(many) == 0
    }

    fn pick<'a, T>(&mut self, all: &'a [T]) -> Option<&'a T> {
        (!all.is_empty()).then(|| &all[self.roll(all.len())])
    }
}

/// Each list of events in an answer, wherever it stands.
fn each_list(value: &mut Value, change: &mut impl FnMut(&mut Vec<Value>)) {
    match value {
        Value::Array(all) if all.iter().any(|one| one["type"].is_string()) => change(all),
        Value::Array(all) => all.iter_mut().for_each(|one| each_list(one, change)),
        Value::Object(all) => all.values_mut().for_each(|one| each_list(one, change)),
        _ => (),
    }
}

fn twist(dice: &mut Dice, all: &mut Vec<Value>, pool: &mut Vec<Value>, users: &[String]) {
    for event in all.iter() {
        if pool.len() < 400 {
            pool.push(event.clone());
        } else {
            let at = dice.roll(pool.len());
            pool[at] = event.clone();
        }
    }
    if !dice.one_in(3) {
        return;
    }
    let at = dice.roll(all.len().max(1));
    let Some(kind) = all.get(at).map(|one| one["type"].clone()) else {
        return;
    };
    let alike: Vec<_> = pool.iter().filter(|one| one["type"] == kind).collect();
    let other = dice.pick(&alike).map(|one| (*one).clone());
    let any = dice.pick(pool).cloned();
    let user = dice.pick(users).cloned().unwrap();
    match dice.roll(13) {
        0 => {
            let with = dice.roll(all.len());
            all.swap(at, with);
        }
        1 => drop(all.remove(at)),
        2 => all.insert(at, any.unwrap()),
        3 => all.insert(at, other.unwrap()),
        4 => all[at]["sender"] = json!(user),
        5 => {
            let days = dice.roll(60) as i64 - 30;
            let time = all[at]["origin_server_ts"].as_i64().unwrap_or(0);
            all[at]["origin_server_ts"] = json!((time + days * 86_400_000).max(0));
        }
        6 => all[at]["event_id"] = any.unwrap()["event_id"].clone(),
        7 => all[at]["content"] = other.unwrap()["content"].clone(),
        8 => {
            let deletion = json!({
                "type": "m.room.redaction", "sender": user, "event_id": format!("$no{}", dice.roll(9999)),
                "origin_server_ts": all[at]["origin_server_ts"], "content": {},
                "redacts": all[at]["event_id"],
            });
            all[at]["unsigned"] = json!({ "redacted_because": deletion });
            all[at]["content"] = json!({});
        }
        9 => {
            let deletion = json!({
                "type": "m.room.redaction", "sender": user, "event_id": format!("$de{}", dice.roll(9999)),
                "origin_server_ts": all[at]["origin_server_ts"],
                "content": { "redacts": all[at]["event_id"] }, "redacts": all[at]["event_id"],
            });
            all.push(deletion);
        }
        10 => {
            if let Some(text) = all[at]["content"]["ciphertext"].as_str() {
                let mut text = text.as_bytes().to_vec();
                let place = dice.roll(text.len().max(1));
                text[place] = b"ABCDabcd0123"[dice.roll(12)];
                all[at]["content"]["ciphertext"] = json!(String::from_utf8(text).unwrap());
            }
        }
        11 => all[at]["state_key"] = json!(user),
        _ => {
            let member = json!({
                "type": "m.room.member", "sender": user, "state_key": dice.pick(users).unwrap(),
                "event_id": format!("$me{}", dice.roll(9999)),
                "origin_server_ts": all[at]["origin_server_ts"],
                "content": { "membership": (["join", "invite", "leave", "ban"][dice.roll(4)]) },
            });
            all.insert(at, member);
        }
    }
}

/// What the server says about people's devices and their one-time keys.
fn mix_up(dice: &mut Dice, answer: &mut Value) {
    let places = [
        "device_keys",
        "one_time_keys",
        "master_keys",
        "self_signing_keys",
    ];
    let place = places[dice.roll(places.len())];
    let Some(all) = answer[place].as_object_mut() else {
        return;
    };
    let users: Vec<_> = all.keys().cloned().collect();
    let (Some(one), Some(other)) = (dice.pick(&users).cloned(), dice.pick(&users).cloned()) else {
        return;
    };
    match dice.roll(3) {
        0 => drop(all.remove(&one)),
        1 => {
            let theirs = all[&other].clone();
            all.insert(one, theirs);
        }
        _ => {
            if let Some(devices) = all[&one].as_object_mut()
                && let Some(name) = dice
                    .pick(&devices.keys().cloned().collect::<Vec<_>>())
                    .cloned()
            {
                devices.remove(&name);
            }
        }
    }
}

/// Everything that is shown in a chat as written by somebody.
async fn shown(who: &Device, room: &str) -> Vec<(String, String)> {
    let open = Box::pin(
        who.engine
            .dispatch("timeline.open", json!({ "room": room })),
    );
    let Ok(open) = timeout(Duration::from_secs(60), open)
        .await
        .expect("the chat never opened")
    else {
        return Vec::new();
    };
    let items = open["items"].as_array().cloned().unwrap_or_default();
    let said = items.iter().filter_map(|item| {
        let text = item["text"].as_str().filter(|text| !text.is_empty())?;
        Some((item["sender"].as_str()?.to_owned(), text.to_owned()))
    });
    said.collect()
}

/// As far back as the chat goes on this device.
async fn all_shown(who: &Device, room: &str) -> Vec<(String, String)> {
    let mut all = shown(who, room).await;
    for _ in 0..10 {
        code(who, "timeline.older", json!({ "room": room })).await;
        let more = shown(who, room).await;
        if more.len() <= all.len() {
            break;
        }
        all = more;
    }
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_lies_by_chance_shows_nobody_anything_false() {
    let Some(server) = server() else { return };
    let number = |name: &str, or: u64| {
        let asked = std::env::var(name).ok();
        asked.and_then(|one| one.parse().ok()).unwrap_or(or)
    };
    let (seed, rounds) = (number("NACRE_TEST_SEED", 1), number("NACRE_TEST_ROUNDS", 1));
    for seed in seed..seed + rounds {
        println!("seed {seed}");
        lies_by_chance(&server, seed).await;
    }
}

async fn lies_by_chance(server: &str, seed: u64) {
    static PANICS: AtomicUsize = AtomicUsize::new(0);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.fetch_add(1, Ordering::Relaxed);
        before(info);
    }));

    let liar = Liar::new(server).await;
    let (alice, bob, carol) = tokio::join!(
        register(&liar.address, "alice"),
        register(&liar.address, "bob"),
        register(&liar.address, "carol")
    );
    let recovery = alice.2.clone();
    let mut people: Vec<_> = [alice, bob, carol]
        .into_iter()
        .map(|(device, id, _)| (device, id))
        .collect();
    let [(alice, alice_id), (bob, bob_id), (carol, carol_id)] = &people[..] else {
        unreachable!();
    };
    let (alice_id, bob_id, carol_id) = (alice_id.clone(), bob_id.clone(), carol_id.clone());
    let crew = group(alice, &[(bob, &bob_id), (carol, &carol_id)]).await;
    let two = chat(alice, bob, &bob_id).await;
    let rooms = [crew.clone(), two.clone()];
    let users: Vec<_> = people.iter().map(|(_, id)| id.clone()).collect();

    let mut lies = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut pool = Vec::new();
    let known = users.clone();
    let lie = move |path: &str, answer: &mut Value| {
        if path.contains("/keys/") {
            if lies.one_in(8) {
                mix_up(&mut lies, answer);
            }
        } else if !path.contains("/room_keys/") {
            each_list(answer, &mut |all| twist(&mut lies, all, &mut pool, &known));
        }
    };
    liar.tell(lie);

    let mut dice = Dice(seed.wrapping_mul(0xd134_2543_de82_ef95) | 1);
    let mut written: Vec<(String, String, String)> = Vec::new();
    // What each device has shown, and what its writer took back or changed since, or tried to.
    let mut seen = BTreeSet::<(usize, String, String)>::new();
    let mut may_go = BTreeSet::<String>::new();
    let (mut after, mut fine, mut did_all) = (Vec::new(), 0, Vec::new());
    let steps = 60;
    for step in 0..steps {
        if step == steps / 2 {
            let remove = json!({ "room": crew, "user": carol_id });
            let said = code(&people[0].0, "rooms.remove", remove).await;
            println!("Carol is out: {said}");
        }
        // Alice has a laptop too from now on, if the server lets her.
        if step == steps / 3 {
            let laptop = Device::new().await;
            let sign_in =
                json!({ "server": liar.address, "username": alice_id, "password": PASSWORD });
            let mut said = vec![code(&laptop, "account.login", sign_in).await];
            for _ in 0..3 {
                let unlock = json!({ "recovery_key": recovery });
                said.push(code(&laptop, "trust.unlock_recovery", unlock).await);
                if said.last() == Some(&"fine") {
                    break;
                }
            }
            println!("the laptop: {said:?}");
            people.push((laptop, alice_id.clone()));
        }
        if step == steps * 2 / 3 {
            let (bob, _) = people.remove(1);
            people.insert(1, (bob.starts_again().await, bob_id.clone()));
        }
        let at = dice.roll(people.len());
        let (device, user) = &people[at];
        let room = &rooms[dice.roll(2)];
        let text = format!("word{seed}n{step}x{:08x}", dice.roll(usize::MAX >> 34));
        let mine: Vec<_> = written
            .iter()
            .filter(|(in_room, by, _)| in_room == room && by == user)
            .map(|(.., text)| text.clone())
            .collect();
        let open = device
            .engine
            .dispatch("timeline.open", json!({ "room": room }));
        let open = Box::pin(open).await.unwrap_or_default();
        let items = open["items"].as_array().cloned().unwrap_or_default();
        let last = mine.last().and_then(|text| find(&items, text).cloned());
        written.push((room.clone(), user.clone(), text.clone()));
        let did = dice.roll(8);
        if let (0 | 1, Some(last)) = (did, &last) {
            may_go.insert(last["text"].as_str().unwrap_or_default().to_owned());
        }
        let (command, args) = match (did, last) {
            (0, Some(last)) => (
                "timeline.edit",
                json!({ "room": room, "event": last["event"], "text": text }),
            ),
            (1, Some(last)) => (
                "timeline.delete",
                json!({ "room": room, "event": last["event"] }),
            ),
            _ => ("timeline.send", json!({ "room": room, "text": text })),
        };
        let does = Box::pin(device.engine.dispatch(command, args));
        let did = timeout(Duration::from_secs(90), does)
            .await
            .unwrap_or_else(|_| panic!("{command} never came back (seed {seed}, step {step})"));
        fine += usize::from(did.is_ok());
        did_all.push(format!("{step}: {command} by {at} {user} {text}"));
        if step >= steps / 2 && *room == crew && at == 0 {
            after.push(text);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        if step % 10 == 9 {
            for (at, (device, reader)) in people.iter().enumerate() {
                for room in &rooms {
                    let mut now = all_shown(device, room).await;
                    let mut missing: Vec<&(usize, String, String)> = Vec::new();
                    // What is older can take a few tries while the server lies.
                    for _ in 0..8 {
                        missing = seen
                            .iter()
                            .filter(|(who, place, ..)| (*who, place) == (at, room))
                            .filter(|(.., text)| !may_go.contains(text))
                            .filter(|(.., text)| !now.iter().any(|(_, one)| one == text))
                            .collect();
                        if missing.is_empty() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        now = all_shown(device, room).await;
                    }
                    if !missing.is_empty() {
                        let open = json!({ "room": room });
                        let open = Box::pin(device.engine.dispatch("timeline.open", open));
                        println!("{:#}", open.await.unwrap_or_default());
                    }
                    assert!(
                        missing.is_empty(),
                        "gone from what {reader} had: {missing:?} (seed {seed}, step {step})\n{did_all:#?}"
                    );
                    seen.extend(now.iter().map(|(_, text)| (at, room.clone(), text.clone())));
                    for (by, text) in now {
                        let is_right = written.contains(&(room.clone(), by.clone(), text.clone()));
                        let whose = written.iter().find(|(.., one)| *one == text);
                        if !is_right {
                            let open = json!({ "room": room });
                            let open = device.engine.dispatch("timeline.open", open);
                            println!("{:#}", Box::pin(open).await.unwrap_or_default());
                            println!("{did_all:#?}");
                        }
                        assert!(
                            is_right,
                            "{reader} sees “{text}” by {by} in {room}, really {whose:?}, the two are in {two} (seed {seed}, step {step})"
                        );
                        let is_hidden = *reader == carol_id && after.contains(&text);
                        assert!(!is_hidden, "Carol reads “{text}” (seed {seed})");
                    }
                }
            }
        }
    }
    println!("{fine} of {steps} went well");

    // Once it's honest again, everything goes on by itself.
    liar.be_honest();
    let (mut arrived, mut said) = (0, vec![""; 4]);
    for round in 0..30 {
        arrived = 0;
        for (at, one) in said.iter_mut().enumerate() {
            let (device, user) = &people[at % 2];
            let room = &rooms[at / 2];
            let text = format!("word{seed}last{at}x{round}");
            if *one != "fine" {
                written.push((room.clone(), user.clone(), text.clone()));
                let send = json!({ "room": room, "text": text });
                *one = code(device, "timeline.send", send).await;
            }
            let last = format!("word{seed}last{at}x");
            let now = shown(&people[1 - at % 2].0, room).await;
            arrived += usize::from(now.iter().any(|(_, text)| text.starts_with(&last)));
        }
        if arrived == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    println!("honest again: {said:?}, {arrived} of 4 arrived");
    for (by, text) in shown(&people[2].0, &crew).await {
        assert!(
            !after.contains(&text),
            "Carol reads “{text}” by {by} (seed {seed})"
        );
    }
    for (path, body) in liar.take(|_| true) {
        let body = body.to_string();
        let leak = written
            .iter()
            .find(|(.., text)| body.contains(text) || path.contains(text));
        assert!(leak.is_none(), "{leak:?} went to {path} (seed {seed})");
    }
    assert_eq!(
        PANICS.load(Ordering::Relaxed),
        0,
        "something panicked (seed {seed})"
    );
}

async fn code(device: &Device, command: &str, args: Value) -> &'static str {
    match timeout(
        Duration::from_secs(90),
        Box::pin(device.engine.dispatch(command, args)),
    )
    .await
    {
        Ok(Ok(_)) => "fine",
        Ok(Err(error)) => error.code,
        Err(_) => panic!("{command} never came back"),
    }
}
