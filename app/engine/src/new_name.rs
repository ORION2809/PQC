//! Tells each chat that this user has a new name or picture.
//!
//! The server takes one message every two seconds for long, and the user wants to write meanwhile. So
//! somebody with hundreds of chats needs a while for it, and goes on after the next start.

use std::{
    sync::{Arc, LazyLock, Weak},
    time::Duration,
};

use matrix_sdk::{Client, ruma::OwnedRoomId};
use matrix_sdk_ui::sync_service::State;
use serde_json::json;
use tokio::sync::{Mutex, watch};

use crate::{Active, Engine, Error, names::NEW_NAME};

const KEY: &[u8] = b"nacre.names.untold";
/// So many chats hear of it at once. It's those where somebody wrote last.
const AT_ONCE: usize = 20;
const THEN: Duration = Duration::from_secs(4);
/// The list is read and written by both sides.
static LIST: Mutex<()> = Mutex::const_new(());
/// To all accounts that are open in this process. In the tests there are many.
static NEWS: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::Sender::new(()));

async fn load(client: &Client) -> Vec<OwnedRoomId> {
    let saved = client.state_store().get_custom_value(KEY).await;
    let saved = saved.ok().flatten();
    saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

async fn save(client: &Client, list: &[OwnedRoomId]) {
    let store = client.state_store();
    let saved = if list.is_empty() {
        store.remove_custom_value(KEY).await.map(|_| ())
    } else {
        let list = serde_json::to_vec(list).expect("plain data");
        store.set_custom_value(KEY, list).await.map(|_| ())
    };
    if let Err(error) = saved {
        tracing::warn!("Who hears of the new name couldn't be noted: {error}");
    }
}

/// From now on every chat has to hear of it.
pub(crate) async fn note(client: &Client) {
    let mut rooms = client.joined_rooms();
    rooms.retain(|room| room.joined_members_count() >= 2);
    rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
    let rooms: Vec<_> = rooms.iter().map(|room| room.room_id().to_owned()).collect();
    {
        let _turn = LIST.lock().await;
        save(client, &rooms).await;
    }
    NEWS.send_replace(());
}

impl Engine {
    pub(crate) fn tell_the_new_name(&self, active: &Arc<Active>) {
        let account = Arc::downgrade(active);
        active.spawn(async move {
            let mut at_once = 0;
            let mut news = NEWS.subscribe();
            loop {
                if !is_online(&account).await {
                    return;
                }
                let Some(client) = account.upgrade().map(|active| active.client.clone()) else {
                    return;
                };
                let Some(id) = load(&client).await.into_iter().next() else {
                    drop(client);
                    at_once = 0;
                    if news.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                if let Some(room) = client.get_room(&id)
                    && let Err(error) = room
                        .send_raw(NEW_NAME, json!({}))
                        .await
                        .map_err(Error::from)
                {
                    tracing::warn!(
                        "Somebody hears of the new name only later: {}",
                        error.message
                    );
                    if error.is_for_now() {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        continue;
                    }
                }
                {
                    let _turn = LIST.lock().await;
                    let mut left = load(&client).await;
                    left.retain(|one| *one != id);
                    save(&client, &left).await;
                }
                at_once += 1;
                if at_once >= AT_ONCE {
                    tokio::time::sleep(THEN).await;
                }
            }
        });
    }
}

/// Waits for the connection. False once the account is closed.
pub(crate) async fn is_online(account: &Weak<Active>) -> bool {
    let Some(mut state) = account.upgrade().map(|active| active.sync.state()) else {
        return false;
    };
    while !matches!(state.get(), State::Running) {
        if state.next().await.is_none() {
            return false;
        }
    }
    true
}
