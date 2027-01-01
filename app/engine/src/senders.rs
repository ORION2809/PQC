//! Who sent the keys of older messages.
//!
//! Somebody loses a phone and removes it. Whoever has it knows the key of the backup, and with the server's help they
//! could write keys there that say they're from a contact. So what a new phone gets from there says nothing about who
//! sent it, and years of chats would stand there with a warning. Another device of the user that was there all the
//! time has the same keys from those who sent them, and says so, encrypted.

use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, ToDeviceMessage,
    encryption::identities::Device,
    ruma::{OwnedDeviceId, OwnedRoomId},
};
use matrix_sdk_base::crypto::store::SenderOf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, watch};

use crate::{
    Active, Engine, Result, devices,
    disappearing::{internal, now},
    new_name, own, trust,
};

/// Which keys it's about.
const ASK: &str = "io.github.orion2809.senders_ask";
const SAY: &str = "io.github.orion2809.senders";
/// What each of the others was asked about last.
const ASKED: &[u8] = b"nacre.senders.asked";
/// The devices whose word about that was taken.
const FROM: &[u8] = b"nacre.senders.from";
/// So many keys in one question. The server takes 64 KB at once.
const ASKS_AT_ONCE: usize = 200;
const BYTES_AT_ONCE: usize = 30_000;
/// Somebody with that many has other worries.
const MOST: usize = 20_000;
const HOUR: Duration = Duration::from_secs(60 * 60);
/// Questions and answers from one of the user's other devices. Each can take a moment.
const MOST_AN_HOUR: u32 = 1000;
/// An answer can get lost, or the app there is closed before it's whole. After so many minutes it's asked again, and
/// once a day at last.
const AGAIN: [u64; 4] = [10, 60, 6 * 60, 24 * 60];
const TRIES: usize = 30;

static NEWS: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::Sender::new(()));

#[derive(Serialize, Deserialize)]
struct Question {
    keys: BTreeMap<OwnedRoomId, Vec<String>>,
    /// The name of the whole question, with its last part.
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    senders: Vec<SenderOf>,
    /// That was all, to the question of this name.
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
}

/// What another device was asked last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Asked {
    about: String,
    at: u64,
    tries: usize,
    done: bool,
}

impl Asked {
    /// How long until it's asked about that. Nothing if it isn't.
    fn waits(&self, about: &str, now: u64) -> Option<Duration> {
        if self.about != about {
            return Some(Duration::ZERO);
        }
        if self.done || self.tries >= TRIES {
            return None;
        }
        let pause = AGAIN[self.tries.saturating_sub(1).min(AGAIN.len() - 1)] * 60 * 1000;
        // The clock can have been set back.
        let passed = now.abs_diff(self.at);
        Some(Duration::from_millis(pause.saturating_sub(passed)))
    }
}

/// There may be keys now that don't say who sent them.
pub(crate) fn look() {
    NEWS.send_replace(());
}

/// This one may have taken the question for a stranger's until now: its owner hadn't said yet whose device this is.
pub(crate) async fn ask_again(client: &Client, mark: &str) -> Result<()> {
    change_asked(client, |asked| drop(asked.remove(mark))).await?;
    look();
    Ok(())
}

async fn asked(client: &Client) -> Result<BTreeMap<String, Asked>> {
    let asked = client.state_store().get_custom_value(ASKED).await?;
    Ok(asked
        .and_then(|asked| serde_json::from_slice(&asked).ok())
        .unwrap_or_default())
}

async fn change_asked(
    client: &Client,
    change: impl FnOnce(&mut BTreeMap<String, Asked>),
) -> Result<()> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let mut all = asked(client).await?;
    change(&mut all);
    let all = serde_json::to_vec(&all)?;
    client.state_store().set_custom_value(ASKED, all).await?;
    Ok(())
}

/// One of each chat, then the next of each. Whoever fills a chat with keys takes no place from another chat.
fn take_turns(keys: &mut Vec<(OwnedRoomId, String)>) {
    keys.sort();
    let (mut before, mut at) = (None, 0);
    let mut turns: Vec<_> = std::mem::take(keys)
        .into_iter()
        .map(|one| {
            at = if before.as_ref() == Some(&one.0) {
                at + 1
            } else {
                0
            };
            before = Some(one.0.clone());
            (at, one)
        })
        .collect();
    turns.sort();
    keys.extend(turns.into_iter().map(|(_, one)| one));
}

/// Each of the user's other devices is asked about the same keys until it has answered. The server keeps the question
/// for one that is away. Returns when there's something to ask again.
async fn ask(client: &Client) -> Result<Option<Duration>> {
    let keys = client.encryption().sessions_without_sender().await;
    let mut keys = keys.map_err(internal)?;
    if keys.is_empty() {
        return Ok(None);
    }
    take_turns(&mut keys);
    keys.truncate(MOST);
    let mut hash = Sha256::new();
    for (room, key) in &keys {
        hash.update(room.as_bytes());
        hash.update(key.as_bytes());
    }
    let about = matrix_sdk_base::crypto::vodozemac::base64_encode(hash.finalize());
    let all = asked(client).await?;
    let mut next: Option<Duration> = None;
    for device in trust::devices_to_tell(client).await? {
        let mark = devices::mark(&device);
        let last = all.get(&mark).cloned().unwrap_or_default();
        let Some(mut waits) = last.waits(&about, now()) else {
            continue;
        };
        if waits.is_zero() {
            let tries = if last.about == about { last.tries } else { 0 };
            let asked = Asked {
                about: about.clone(),
                at: now(),
                tries: tries + 1,
                done: false,
            };
            waits = asked.waits(&about, now()).unwrap_or(HOUR);
            // Before the answer can come.
            change_asked(client, |all| drop(all.insert(mark, asked))).await?;
            let mut parts = keys.chunks(ASKS_AT_ONCE).peekable();
            while let Some(part) = parts.next() {
                let mut keys: BTreeMap<_, Vec<_>> = BTreeMap::new();
                for (room, key) in part {
                    keys.entry(room.clone()).or_default().push(key.clone());
                }
                let about = parts.peek().is_none().then(|| about.clone());
                let question = Question { keys, about };
                let missed = own::send_as(client, vec![&device], ASK, &question).await?;
                if !missed.is_empty() {
                    break;
                }
            }
        }
        next = Some(next.map_or(waits, |next| next.min(waits)));
    }
    Ok(next)
}

async fn answer(client: &Client, by: &Device, message: &ToDeviceMessage) -> Result<()> {
    let Some(Question { keys, about }) = message.raw.get_field::<Question>("content")? else {
        return Ok(());
    };
    let keys = keys
        .into_iter()
        .flat_map(|(room, keys)| keys.into_iter().map(move |key| (room.clone(), key)));
    let keys: Vec<_> = keys.take(ASKS_AT_ONCE).collect();
    let senders = client.encryption().senders_of(&keys).await;
    let mut parts: Vec<Vec<SenderOf>> = vec![Vec::new()];
    let mut bytes = 0;
    for one in senders.map_err(internal)? {
        let long = serde_json::to_vec(&one)?.len();
        bytes += long;
        if bytes > BYTES_AT_ONCE {
            parts.push(Vec::new());
            bytes = long;
        }
        parts.last_mut().expect("never empty").push(one);
    }
    let last = parts.len() - 1;
    for (number, senders) in parts.into_iter().enumerate() {
        let about = about.clone().filter(|_| number == last);
        if senders.is_empty() && about.is_none() {
            continue;
        }
        let answer = Answer { senders, about };
        if !own::send_as(client, vec![by], SAY, &answer)
            .await?
            .is_empty()
        {
            tracing::info!("It asks again who sent some keys");
            return Ok(());
        }
    }
    Ok(())
}

async fn from(client: &Client) -> Result<BTreeSet<OwnedDeviceId>> {
    let saved = client.state_store().get_custom_value(FROM).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

async fn hear(active: &Active, message: &ToDeviceMessage) -> Result<()> {
    let client = &active.client;
    // Or it could be removed in between, and what it said would stay.
    let _turn = active.own_devices.lock().await;
    let Some(by) = trust::own_device_of(client, message).await else {
        return Ok(());
    };
    let Some(Answer { senders, about }) = message.raw.get_field::<Answer>("content")? else {
        return Ok(());
    };
    let mut from = from(client).await?;
    if from.insert(by.device_id().to_owned()) {
        let store = client.state_store();
        let from = serde_json::to_vec(&from)?;
        store.set_custom_value(FROM, from).await?;
    }
    let taken = client.encryption();
    let taken = taken.take_senders_from(by.device_id(), senders).await;
    let taken = taken.map_err(internal)?;
    tracing::info!("Another device knows who sent {taken} keys");
    if let Some(about) = about {
        change_asked(client, |all| {
            let asked = all.get_mut(&devices::mark(&by));
            if let Some(asked) = asked.filter(|asked| asked.about == about) {
                asked.done = true;
            }
        })
        .await?;
    }
    Ok(())
}

/// These were removed, each at its time by the clock here. What they have said since then doesn't count.
pub(crate) async fn doubt(client: &Client, out: &BTreeMap<String, u64>) -> Result<()> {
    for id in from(client).await? {
        if let Some(since) = out.get(id.as_str()) {
            let doubted = client.encryption();
            let doubted = doubted.doubt_senders_from_device(&id, *since).await;
            let doubted = doubted.map_err(internal)?;
            if doubted > 0 {
                tracing::warn!("A removed device had said who sent {doubted} keys");
                // The others have answered that, and it didn't count because this one had been quicker.
                change_asked(client, BTreeMap::clear).await?;
            }
        }
    }
    look();
    Ok(())
}

impl Engine {
    pub(crate) fn watch_senders(&self, active: &Arc<Active>) {
        let kinds = vec![ASK.into(), SAY.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        let account = Arc::downgrade(active);
        active.spawn(async move {
            let mut messages = pin!(messages);
            let mut lately: BTreeMap<String, (Instant, u32)> = BTreeMap::new();
            while let Some(message) = messages.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let Some(by) = trust::own_device_of(&active.client, &message).await else {
                    tracing::warn!("Somebody else asks or says who sent a key");
                    continue;
                };
                let count = lately
                    .entry(devices::mark(&by))
                    .or_insert((Instant::now(), 0));
                if count.0.elapsed() > HOUR {
                    *count = (Instant::now(), 0);
                }
                count.1 += 1;
                if count.1 > MOST_AN_HOUR {
                    tracing::warn!("Too much about who sent which key");
                    continue;
                }
                let kind = message.raw.get_field::<String>("type").ok().flatten();
                let done = match kind.as_deref() {
                    Some(ASK) => answer(&active.client, &by, &message).await,
                    _ => hear(&active, &message).await,
                };
                if let Err(error) = done {
                    tracing::warn!("Nothing came of a word on who sent a key: {error}");
                }
            }
        });
        let account = Arc::downgrade(active);
        active.spawn(ask_when_needed(account));
    }
}

async fn ask_when_needed(account: Weak<Active>) {
    let mut news = NEWS.subscribe();
    loop {
        // The list of the user's devices comes first, and often several things happen at once.
        tokio::time::sleep(Duration::from_secs(10)).await;
        if !new_name::is_online(&account).await {
            return;
        }
        let Some(client) = account.upgrade().map(|active| active.client.clone()) else {
            return;
        };
        news.mark_unchanged();
        let next = ask(&client).await;
        drop(client);
        let next = next.unwrap_or_else(|error| {
            tracing::info!("The others are asked later who sent some keys: {error}");
            Some(Duration::from_secs(5 * 60))
        });
        // An hour too long doesn't matter, and a computer that sleeps counts none of it.
        let next = tokio::time::sleep(next.unwrap_or(HOUR).min(HOUR));
        tokio::select! {
            () = next => (),
            is_there = news.changed() => if is_there.is_err() { return },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_with_many_keys_leaves_places_for_the_others() {
        let room = |name: &str| -> OwnedRoomId { name.try_into().unwrap() };
        let many = (0..50).map(|n| (room("!a:x"), format!("{n:02}")));
        let mut keys: Vec<_> = many.collect();
        keys.push((room("!b:x"), "one".to_owned()));
        keys.push((room("!c:x"), "one".to_owned()));
        let all: BTreeSet<_> = keys.iter().cloned().collect();
        take_turns(&mut keys);
        assert_eq!(keys.iter().cloned().collect::<BTreeSet<_>>(), all);
        assert_eq!(keys.len(), 52);
        let first: Vec<_> = keys[..4].iter().map(|(room, _)| room.as_str()).collect();
        assert_eq!(first, ["!a:x", "!b:x", "!c:x", "!a:x"]);
    }

    #[test]
    fn the_others_are_asked_until_they_have_answered() {
        const MINUTE: u64 = 60 * 1000;
        let minutes = |waits: Option<Duration>| waits.map(|waits| waits.as_secs() / 60);
        let mut asked = Asked::default();
        assert_eq!(minutes(asked.waits("these", MINUTE)), Some(0));
        asked = Asked {
            about: "these".to_owned(),
            at: MINUTE,
            tries: 1,
            done: false,
        };
        assert_eq!(minutes(asked.waits("these", 4 * MINUTE)), Some(7));
        assert_eq!(minutes(asked.waits("these", 12 * MINUTE)), Some(0));
        assert_eq!(minutes(asked.waits("others", MINUTE)), Some(0));
        asked.tries = 9;
        assert_eq!(minutes(asked.waits("these", MINUTE)), Some(24 * 60));
        let never = Asked {
            tries: TRIES,
            ..asked.clone()
        };
        assert_eq!(never.waits("these", u64::MAX), None);
        asked.done = true;
        assert_eq!(asked.waits("these", u64::MAX), None);
        assert_eq!(minutes(asked.waits("more", 0)), Some(0));
    }
}
