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
/// After something that didn't work.
const LATER: Duration = Duration::from_secs(30);
/// The list is read and written by both sides.
static LIST: Mutex<()> = Mutex::const_new(());
/// To all accounts that are open in this process. In the tests there are many.
static NEWS: LazyLock<watch::Sender<()>> = LazyLock::new(|| watch::Sender::new(()));

/// An error when it can't be read right now. Whoever took that for an empty one would write over it.
async fn load(client: &Client) -> Result<Vec<OwnedRoomId>, matrix_sdk_base::StoreError> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    Ok(saved.unwrap_or_default())
}

/// Returns whether that worked.
async fn save(client: &Client, list: &[OwnedRoomId]) -> bool {
    let store = client.state_store();
    let saved = if list.is_empty() {
        store.remove_custom_value(KEY).await.map(|_| ())
    } else {
        let list = serde_json::to_vec(list).expect("plain data");
        store.set_custom_value(KEY, list).await.map(|_| ())
    };
    if let Err(error) = &saved {
        tracing::warn!("Who hears of the new name couldn't be noted: {error}");
    }
    saved.is_ok()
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
                let Ok(list) = load(&client).await else {
                    drop(client);
                    tokio::time::sleep(LATER).await;
                    continue;
                };
                let Some(id) = list.into_iter().next() else {
                    drop(client);
                    at_once = 0;
                    if news.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                let mut heard = true;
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
                    heard = !error.is_for_now() && error.code != "disk_full";
                }
                let is_noted = {
                    let _turn = LIST.lock().await;
                    match load(&client).await {
                        Ok(mut left) => {
                            let was_there = left.contains(&id);
                            left.retain(|one| *one != id);
                            // The server can refuse one chat for long, and the others shouldn't wait for it.
                            if !heard && was_there {
                                left.push(id);
                            }
                            save(&client, &left).await
                        }
                        Err(_) => false,
                    }
                };
                if !heard || !is_noted {
                    drop(client);
                    tokio::time::sleep(LATER).await;
                    continue;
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
