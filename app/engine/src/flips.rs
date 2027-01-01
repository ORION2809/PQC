//! Pins, and marks as unread, that the server hasn't heard of yet.
//!
//! Both stand in the account at the server. They count here from the press on, also without a connection, and the
//! server hears of them as soon as it can, also after the app was closed in between.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use matrix_sdk::{
    Client, Room,
    ruma::{OwnedRoomId, RoomId},
};
use matrix_sdk_ui::sync_service::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, error::Error, reads, rooms};

const STORE_KEY: &[u8] = b"nacre.untold_flips";
/// The server repeats it within a moment. What it says after that counts.
const REPEATED: Duration = Duration::from_secs(10);
/// On a bad line one answer can get lost.
const ONCE_MORE: [u64; 4] = [3, 10, 30, 60];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) enum What {
    Pinned,
    Marked,
}

#[derive(Clone, Serialize, Deserialize)]
struct Flip {
    room: OwnedRoomId,
    what: What,
    on: bool,
    /// How far the chat was read when it was marked.
    #[serde(default)]
    read: reads::ReadTo,
    /// Whether it was pinned at the server then.
    #[serde(default)]
    was: Option<bool>,
    /// The server knows it, and may not have repeated it yet.
    #[serde(skip)]
    told: bool,
    /// Which press it was. Another one can come while this one is on its way.
    #[serde(skip)]
    press: u64,
}

type Turns = BTreeMap<(OwnedRoomId, What), Arc<tokio::sync::Mutex<()>>>;

#[derive(Default)]
pub(crate) struct Flips {
    all: Mutex<Vec<Flip>>,
    /// Who tells the server. One chat doesn't wait for another.
    turns: Mutex<Turns>,
    presses: Mutex<u64>,
    /// Whoever writes them down, so that an older list doesn't come after a newer one.
    writes: tokio::sync::Mutex<()>,
}

impl Flips {
    pub(crate) async fn load(client: &Client) -> Self {
        let saved = client.state_store().get_custom_value(STORE_KEY).await;
        let saved = saved.ok().flatten();
        let all = saved.and_then(|saved| serde_json::from_slice::<Vec<Flip>>(&saved).ok());
        let mut all = all.unwrap_or_default();
        let mut press = 0;
        for flip in &mut all {
            press += 1;
            flip.press = press;
        }
        Self {
            all: Mutex::new(all),
            presses: Mutex::new(press),
            ..Self::default()
        }
    }

    fn all(&self) -> std::sync::MutexGuard<'_, Vec<Flip>> {
        self.all.lock().expect("not poisoned")
    }

    async fn save(&self, client: &Client) {
        let _turn = self.writes.lock().await;
        let mut untold = self.all().clone();
        untold.retain(|flip| !flip.told);
        let store = client.state_store();
        let saved = if untold.is_empty() {
            store.remove_custom_value(STORE_KEY).await.map(|_| ())
        } else {
            let untold = serde_json::to_vec(&untold).expect("plain data");
            store.set_custom_value(STORE_KEY, untold).await.map(|_| ())
        };
        if let Err(error) = saved {
            tracing::warn!("A pin or a mark couldn't be kept: {error}");
        }
    }

    pub(crate) fn of(&self, room: &RoomId, what: What) -> Option<bool> {
        let all = self.all();
        let flip = all
            .iter()
            .find(|flip| flip.room == room && flip.what == what);
        flip.map(|flip| flip.on)
    }

    fn untold(&self, room: &RoomId, what: What) -> Option<(bool, u64)> {
        let all = self.all();
        let mut all = all.iter();
        let flip = all.find(|flip| flip.room == room && flip.what == what && !flip.told);
        flip.map(|flip| (flip.on, flip.press))
    }

    /// Something newer counts, or the server's word.
    pub(crate) async fn forget(&self, client: &Client, room: &RoomId, what: What) {
        let before = self.of(room, what);
        if before.is_some() {
            self.all()
                .retain(|flip| flip.room != room || flip.what != what);
            self.save(client).await;
        }
    }

    /// What was pressed here counts in the list of chats.
    pub(crate) fn put(&self, room: &Room, chat: &mut Value) {
        if chat.is_null() {
            return;
        }
        for (what, name) in [(What::Pinned, "pinned"), (What::Marked, "marked_unread")] {
            if let Some(on) = self.of(room.room_id(), what) {
                let over = chat["over"] == true && what == What::Marked;
                chat[name] = json!(on && !over);
            }
        }
    }
}

impl Engine {
    pub(crate) async fn flip(
        &self,
        active: &Arc<Active>,
        room: &Room,
        what: What,
        on: bool,
    ) -> Result<()> {
        let press = {
            let mut presses = active.flips.presses.lock().expect("not poisoned");
            *presses += 1;
            *presses
        };
        let id = room.room_id().to_owned();
        {
            let mut all = active.flips.all();
            // The server can know of one that it didn't confirm, or didn't show here yet. So what it shows later isn't from
            // another device for sure.
            let is_sure = !all.iter().any(|flip| flip.room == id && flip.what == what);
            all.retain(|flip| flip.room != id || flip.what != what);
            all.push(Flip {
                room: id.clone(),
                what,
                on,
                read: active.reads.read_to(room),
                was: Some(room.is_favourite()).filter(|_| what == What::Pinned && is_sure),
                told: false,
                press,
            });
        }
        active.flips.save(&active.client).await;
        let only = [id.clone()].into();
        self.emit("rooms.list", rooms::list(active, Some(&only)).await?);
        self.tell_flip(active, id, what);
        Ok(())
    }

    /// Whatever the server hasn't heard yet.
    pub(crate) fn tell_flips(&self, active: &Arc<Active>) {
        let mut all = active.flips.all().clone();
        all.retain(|flip| !flip.told);
        if all.is_empty() {
            return;
        }
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            // The server's first answer says what was read or pinned on another device meanwhile.
            tokio::time::sleep(reads::FIRST_NEWS).await;
            let Some(active) = account.upgrade() else {
                return;
            };
            for flip in all {
                let room = active.client.get_room(&flip.room);
                let is_passed = |room: Room| match flip.what {
                    What::Marked => {
                        flip.read.is_passed(&room) && (flip.on || !active.reads.is_from_here(&room))
                    }
                    What::Pinned => flip.was.is_some_and(|was| was != room.is_favourite()),
                };
                if !room.is_some_and(is_passed) {
                    engine.tell_flip(&active, flip.room, flip.what);
                    continue;
                }
                // Another press can have come since.
                let is_newest = active.flips.untold(&flip.room, flip.what);
                if is_newest.is_some_and(|(_, press)| press == flip.press) {
                    active
                        .flips
                        .forget(&active.client, &flip.room, flip.what)
                        .await;
                    let only = [flip.room].into();
                    if let Ok(list) = rooms::list(&active, Some(&only)).await {
                        engine.emit("rooms.list", list);
                    }
                }
            }
        });
    }

    fn tell_flip(&self, active: &Arc<Active>, id: OwnedRoomId, what: What) {
        let turn = {
            let mut turns = active.flips.turns.lock().expect("not poisoned");
            turns.entry((id.clone(), what)).or_default().clone()
        };
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let told = {
                // The one before still says an older one, and then takes this one along.
                let _turn = turn.lock().await;
                let mut told = None;
                for wait in ONCE_MORE.into_iter().map(Some).chain([None]) {
                    let Some(active) = account.upgrade() else {
                        return;
                    };
                    let Some((on, press)) = active.flips.untold(&id, what) else {
                        break;
                    };
                    let Some(room) = active.client.get_room(&id) else {
                        return active.flips.forget(&active.client, &id, what).await;
                    };
                    let said = match what {
                        What::Pinned => crate::error::soon(room.set_is_favourite(on, None)).await,
                        What::Marked => crate::error::soon(active.reads.flag(&room, on)).await,
                    };
                    if said.as_ref().is_err_and(Error::is_for_now) {
                        // Once the connection is back, it begins anew.
                        let online = matches!(active.sync.state().get(), State::Running);
                        let Some(wait) = wait.filter(|_| online) else {
                            return;
                        };
                        drop(active);
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                        continue;
                    }
                    if let Err(error) = &said {
                        tracing::warn!("The server doesn't take {what:?} for a chat: {error}");
                    }
                    let mut is_newest = false;
                    for flip in active.flips.all().iter_mut() {
                        if flip.room == id && flip.what == what && flip.press == press {
                            (flip.told, is_newest) = (true, true);
                        }
                    }
                    active.flips.save(&active.client).await;
                    if is_newest {
                        told = Some((press, said.map(|_| on).map_err(|_| on)));
                        break;
                    }
                }
                told
            };
            let Some((press, taken)) = told else { return };
            if let Ok(on) = taken {
                let since = std::time::Instant::now();
                tokio::time::sleep(REPEATED).await;
                let client = account.upgrade().map(|active| active.client.clone());
                let is_shown = |room: Room| what != What::Pinned || room.is_favourite() == on;
                // The line broke right after the answer.
                if let Some(client) = client
                    && !client.get_room(&id).is_none_or(is_shown)
                {
                    client.heard_after(Some(since)).await;
                }
            }
            let Some(active) = account.upgrade() else {
                return;
            };
            active.flips.all().retain(|flip| flip.press != press);
            if let (Err(on), Some(room)) = (taken, active.client.get_room(&id)) {
                let what = match what {
                    What::Pinned => "pinned",
                    What::Marked => "marked",
                };
                let name = rooms::name(&room).await;
                let news = serde_json::json!({ "name": name, "what": what, "on": on });
                engine.emit("rooms.not_flipped", news);
            }
            let only = [id].into();
            if let Ok(list) = rooms::list(&active, Some(&only)).await {
                engine.emit("rooms.list", list);
            }
        });
    }
}
