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
use matrix_sdk::{Client, ToDeviceMessage, ruma::OwnedDeviceId, ruma::OwnedRoomId};
use matrix_sdk_base::crypto::store::SenderOf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, watch};

use crate::{
    Active, Engine, Result, calls::Lately, devices, disappearing::internal, new_name, own, trust,
};

/// Which keys it's about.
const ASK: &str = "io.github.orion2809.senders_ask";
const SAY: &str = "io.github.orion2809.senders";
/// What each of the others was asked about last.
const ASKED: &[u8] = b"nacre.senders.asked";
/// The devices whose word about that was taken.
const FROM: &[u8] = b"nacre.senders.from";
/// The server takes 64 KB at once.
const ASKS_AT_ONCE: usize = 200;
const ANSWERS_AT_ONCE: usize = 60;
/// Somebody with that many has other worries.
const MOST: usize = 20_000;
const HOUR: Duration = Duration::from_secs(60 * 60);
/// Messages from the user's other devices. Each can take a moment.
const MOST_AN_HOUR: usize = 2 * MOST / ANSWERS_AT_ONCE;

static NEWS: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::Sender::new(()));
static LATELY: LazyLock<Lately> = LazyLock::new(Lately::default);

#[derive(Serialize, Deserialize)]
struct Question {
    keys: BTreeMap<OwnedRoomId, Vec<String>>,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    senders: Vec<SenderOf>,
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

async fn asked(client: &Client) -> Result<BTreeMap<String, String>> {
    let asked = client.state_store().get_custom_value(ASKED).await?;
    Ok(asked
        .and_then(|asked| serde_json::from_slice(&asked).ok())
        .unwrap_or_default())
}

async fn change_asked(
    client: &Client,
    change: impl FnOnce(&mut BTreeMap<String, String>),
) -> Result<()> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let mut all = asked(client).await?;
    change(&mut all);
    let all = serde_json::to_vec(&all)?;
    client.state_store().set_custom_value(ASKED, all).await?;
    Ok(())
}

/// Each of the user's other devices is asked once about the same keys. The server keeps the question for one that is
/// away.
async fn ask(client: &Client, news: &watch::Receiver<()>) -> Result<()> {
    let keys = client.encryption().sessions_without_sender().await;
    let mut keys = keys.map_err(internal)?;
    if keys.is_empty() {
        return Ok(());
    }
    keys.sort();
    keys.truncate(MOST);
    let mut hash = Sha256::new();
    for (room, key) in &keys {
        hash.update(room.as_bytes());
        hash.update(key.as_bytes());
    }
    let about = matrix_sdk_base::crypto::vodozemac::base64_encode(hash.finalize());
    let asked = asked(client).await?;
    for device in trust::devices_to_tell(client).await? {
        let mark = devices::mark(&device);
        if asked.get(&mark) == Some(&about) {
            continue;
        }
        let mut is_missed = false;
        for part in keys.chunks(ASKS_AT_ONCE) {
            let mut keys: BTreeMap<_, Vec<_>> = BTreeMap::new();
            for (room, key) in part {
                keys.entry(room.clone()).or_default().push(key.clone());
            }
            let missed = own::send_as(client, vec![&device], ASK, &Question { keys }).await?;
            if !missed.is_empty() {
                is_missed = true;
                break;
            }
        }
        // Otherwise it's asked once more in a moment, and that can be this one.
        if !is_missed && !news.has_changed().unwrap_or(true) {
            change_asked(client, |asked| drop(asked.insert(mark, about.clone()))).await?;
        }
    }
    Ok(())
}

async fn answer(client: &Client, message: &ToDeviceMessage) -> Result<()> {
    let Some(by) = trust::own_device_of(client, message).await else {
        tracing::warn!("Somebody else asks who sent a key");
        return Ok(());
    };
    let Some(Question { keys }) = message.raw.get_field::<Question>("content")? else {
        return Ok(());
    };
    let keys = keys
        .into_iter()
        .flat_map(|(room, keys)| keys.into_iter().map(move |key| (room.clone(), key)));
    let keys: Vec<_> = keys.take(ASKS_AT_ONCE).collect();
    let senders = client.encryption().senders_of(&keys).await;
    for senders in senders.map_err(internal)?.chunks(ANSWERS_AT_ONCE) {
        let answer = Answer {
            senders: senders.to_vec(),
        };
        own::send_as(client, vec![&by], SAY, &answer).await?;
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
    // Nobody is removed in between, and then what it said would stay.
    let _turn = active.own_devices.lock().await;
    let Some(by) = trust::own_device_of(client, message).await else {
        tracing::warn!("Somebody else says who sent a key");
        return Ok(());
    };
    let Some(Answer { senders }) = message.raw.get_field::<Answer>("content")? else {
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
            while let Some(message) = messages.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let own = active.client.user_id().expect("signed in");
                if !LATELY.may(own, Instant::now(), MOST_AN_HOUR, HOUR) {
                    tracing::warn!("Too much about who sent which key");
                    continue;
                }
                let kind = message.raw.get_field::<String>("type").ok().flatten();
                let done = match kind.as_deref() {
                    Some(ASK) => answer(&active.client, &message).await,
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
        let asked = ask(&client, &news).await;
        drop(client);
        match asked {
            Ok(()) => {
                if news.changed().await.is_err() {
                    return;
                }
            }
            Err(error) => {
                tracing::info!("The others are asked later who sent some keys: {error}");
                tokio::time::sleep(Duration::from_secs(5 * 60)).await;
            }
        }
    }
}
