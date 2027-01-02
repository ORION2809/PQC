//! What was read here and the server hasn't heard of yet.
//!
//! The number of unread messages of a chat only goes down when the server says how far someone has
//! read. Without a connection it can't, and on a slow one it takes seconds. So what was read here
//! doesn't count here from that moment, and the server hears of it as soon as it can: also after the
//! app was locked or closed in between.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use matrix_sdk::{
    Client, Room,
    ruma::{
        OwnedEventId, OwnedRoomId, RoomId,
        api::client::{config::set_room_account_data, receipt::create_receipt::v3::ReceiptType},
        events::marked_unread::MarkedUnreadEventContent,
    },
};
use matrix_sdk_ui::sync_service::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, error::Error, rooms};

const STORE_KEY: &[u8] = b"nacre.untold_reads";
/// How long it waits after a failure before it tells the server once more.
const ONCE_MORE: Duration = Duration::from_secs(5);
/// By then the first answers after a break are there.
pub(crate) const FIRST_NEWS: Duration = Duration::from_secs(2);

#[derive(Clone, Serialize, Deserialize)]
struct Read {
    /// Up to here.
    event: OwnedEventId,
    /// Only the person's own devices hear of it.
    quietly: bool,
    /// How many were unread, and how many of those were read now.
    total: u64,
    unread: u64,
    /// How many of them name this person, and whether the person had marked the chat.
    mentions: u64,
    marked: bool,
    /// How far this person had read until then, as the server knows it.
    before: Option<OwnedEventId>,
    /// The server knows. The numbers can still be the old ones, for a moment or until the next
    /// message comes.
    #[serde(skip)]
    told: bool,
}

type All = BTreeMap<OwnedRoomId, Read>;

#[derive(Default)]
pub(crate) struct Reads {
    all: Mutex<All>,
    /// What was last said about each chat's mark. It counts here only once the server repeats it.
    flags: Mutex<BTreeMap<OwnedRoomId, bool>>,
    /// Whose mark is on its way. One chat doesn't wait for another.
    turns: Mutex<BTreeMap<OwnedRoomId, Arc<tokio::sync::Mutex<()>>>>,
    /// How often the person marked a chat as unread, or took the mark off, since the start, and which of
    /// the two it was last.
    marks: Mutex<BTreeMap<OwnedRoomId, (u64, bool)>>,
    /// Since when there's a connection again.
    online: Mutex<Option<Instant>>,
    /// Whether there's something in the store.
    kept: AtomicBool,
}

/// How far this person had read, as the server knows it, and as only this device does.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReadTo {
    known: Option<OwnedEventId>,
    untold: Option<OwnedEventId>,
}

impl ReadTo {
    /// Whether somebody has read further since on another device.
    pub(crate) fn is_passed(&self, room: &Room) -> bool {
        let now = known(room);
        self.known.is_some() && now != self.known && (now.is_none() || now != self.untold)
    }
}

pub(crate) fn known(room: &Room) -> Option<OwnedEventId> {
    room.read_receipts().latest_active.map(|last| last.event_id)
}

impl Reads {
    pub(crate) fn read_to(&self, room: &Room) -> ReadTo {
        let untold = self
            .all()
            .get(room.room_id())
            .map(|read| read.event.clone());
        ReadTo {
            known: known(room),
            untold,
        }
    }

    /// The others don't hear that this was read, also not later.
    pub(crate) fn is_quiet(&self, room: &Room, event: &OwnedEventId) {
        let mut all = self.all();
        if let Some(read) = all.get_mut(room.room_id())
            && read.event == *event
        {
            read.quietly = true;
        }
    }

    /// Whether it was this device that read up to where the server says.
    pub(crate) fn is_from_here(&self, room: &Room) -> bool {
        let all = self.all();
        let read = all.get(room.room_id()).map(|read| &read.event);
        read.is_some() && read == known(room).as_ref()
    }

    /// Also when the server's word on it isn't here yet.
    pub(crate) fn is_marked(&self, room: &Room) -> bool {
        let flags = self.flags.lock().expect("not poisoned");
        flags.get(room.room_id()) == Some(&true) || room.is_marked_unread()
    }

    /// Marks a chat as unread, or takes the mark off again, also when it was only just set.
    pub(crate) async fn flag(&self, room: &Room, unread: bool) -> matrix_sdk::Result<()> {
        let id = room.room_id().to_owned();
        // The second of two waits until the server has heard of the first.
        let turn = {
            let mut turns = self.turns.lock().expect("not poisoned");
            turns.entry(id.clone()).or_default().clone()
        };
        let _turn = turn.lock().await;
        let last = {
            let mut flags = self.flags.lock().expect("not poisoned");
            flags.insert(id.clone(), unread)
        };
        if last == Some(!unread) && room.is_marked_unread() == unread {
            let request = set_room_account_data::v3::Request::new(
                room.own_user_id().to_owned(),
                id.clone(),
                &MarkedUnreadEventContent::new(unread),
            )?;
            room.client().send(request).await?;
        } else {
            room.set_unread_flag(unread).await?;
        }
        Ok(())
    }

    pub(crate) async fn load(client: &Client) -> Self {
        let saved = client.state_store().get_custom_value(STORE_KEY).await;
        let saved = saved.ok().flatten();
        Self {
            kept: saved.is_some().into(),
            flags: Default::default(),
            turns: Default::default(),
            marks: Default::default(),
            online: Default::default(),
            all: Mutex::new(
                saved
                    .and_then(|saved| serde_json::from_slice(&saved).ok())
                    .unwrap_or_default(),
            ),
        }
    }

    fn all(&self) -> std::sync::MutexGuard<'_, All> {
        self.all.lock().expect("not poisoned")
    }

    /// Someone switched read receipts off. What waits to be told isn't for others any more either.
    pub(crate) async fn hush(&self, client: &Client) {
        self.all().values_mut().for_each(|read| read.quietly = true);
        self.save(client).await;
    }

    async fn save(&self, client: &Client) {
        let mut all = self.all().clone();
        all.retain(|_, read| !read.told);
        // Most is told at once, and then nothing has to be written.
        if !self.kept.swap(!all.is_empty(), Ordering::Relaxed) && all.is_empty() {
            return;
        }
        let store = client.state_store();
        let saved = if all.is_empty() {
            store.remove_custom_value(STORE_KEY).await.map(|_| ())
        } else {
            let all = serde_json::to_vec(&all).expect("plain data");
            store.set_custom_value(STORE_KEY, all).await.map(|_| ())
        };
        if let Err(error) = saved {
            tracing::warn!("What was read couldn't be kept: {error}");
        }
    }

    /// The person has marked it as unread since, or taken the mark off, and that counts.
    pub(crate) async fn marked(&self, room: &Room, unread: bool) {
        {
            let mut marks = self.marks.lock().expect("not poisoned");
            let last = marks.entry(room.room_id().to_owned()).or_default();
            *last = (last.0 + 1, unread);
        }
        if let Some(read) = self.all().get_mut(room.room_id()) {
            read.marked = false;
        }
        self.save(&room.client()).await;
    }

    pub(crate) fn is_back(&self) {
        *self.online.lock().expect("not poisoned") = Some(Instant::now());
    }

    /// Another device can have switched the receipts off while there was no connection, and this one
    /// hears of it a moment after it's back.
    pub(crate) fn has_heard(&self) -> bool {
        let online = self.online.lock().expect("not poisoned");
        online.is_some_and(|since| since.elapsed() > FIRST_NEWS)
    }

    pub(crate) fn marks(&self, room: &RoomId) -> (u64, bool) {
        let marks = self.marks.lock().expect("not poisoned");
        marks.get(room).copied().unwrap_or_default()
    }

    /// The person marked it as unread while it was on its way that they've read it, and the server took the
    /// mark off with that.
    pub(crate) async fn mark_anew(&self, room: &Room) {
        let id = room.room_id().to_owned();
        let own = room.own_user_id().to_owned();
        let mark = MarkedUnreadEventContent::new(true);
        let Ok(request) = set_room_account_data::v3::Request::new(own, id.clone(), &mark) else {
            return;
        };
        self.flags.lock().expect("not poisoned").insert(id, true);
        if let Err(error) = room.client().send(request).await {
            tracing::warn!("A chat isn't marked as unread any more: {error}");
        }
    }

    /// Takes what was read here off the numbers in the list of chats.
    pub(crate) fn take_off(&self, room: &Room, chat: &mut Value) {
        let mut all = self.all();
        if chat.is_null() {
            return;
        }
        let Some(read) = all.get_mut(room.room_id()) else {
            return;
        };
        let now = room.num_unread_messages();
        let heard = known(room);
        let moved = heard != read.before;
        // From here on the numbers know it themselves. The server can have heard of it although its
        // answer got lost.
        if read.told && (moved || now < read.total)
            || heard.as_ref() == Some(&read.event)
            || moved && now == 0
        {
            // Whoever had read it all and marked it: the numbers say nothing of the mark, and the
            // server still has to hear that it's off.
            if read.marked && !read.told && room.is_marked_unread() {
                (read.unread, read.mentions) = (0, 0);
                chat["marked_unread"] = json!(false);
                return;
            }
            all.remove(room.room_id());
            // The entry can be from before the server's answer.
            if chat["unread"].as_u64().is_some_and(|seen| seen > now) {
                chat["unread"] = json!(now);
                chat["mentions"] = json!(room.num_unread_mentions());
                chat["marked_unread"] = json!(room.is_marked_unread());
            }
            return;
        }
        // Messages that end go out of the number by themselves, and the oldest ones end first: those that were read.
        let gone = read.total.saturating_sub(now);
        let seen = read.unread.saturating_sub(gone);
        for (name, seen) in [("unread", seen), ("mentions", read.mentions)] {
            chat[name] = json!(chat[name].as_u64().unwrap_or(0).saturating_sub(seen));
        }
        if read.marked && !read.told {
            chat["marked_unread"] = json!(false);
        }
    }
}

impl Engine {
    /// Someone has read a chat up to this message, and so many after it are still unread.
    pub(crate) async fn read(
        &self,
        active: &Arc<Active>,
        room: &Room,
        event: OwnedEventId,
        left: u64,
        quietly: bool,
    ) {
        let total = room.num_unread_messages();
        // They read further before, and the server hasn't heard of it yet. It must never hear only of this.
        if let Some(before) = active.reads.all().get_mut(room.room_id())
            && !before.told
            && total >= before.total
            && left > total - before.unread
        {
            before.marked |= room.is_marked_unread();
            return;
        }
        let read = Read {
            event,
            quietly,
            total,
            unread: total.saturating_sub(left),
            // Nobody knows here in which of them they were named.
            mentions: if left == 0 {
                room.num_unread_mentions() + u64::from(rooms::has_missed_call(room).await)
            } else {
                0
            },
            marked: room.is_marked_unread(),
            before: known(room),
            told: false,
        };
        let counted = read.unread > 0 || read.mentions > 0 || read.marked;
        active.reads.all().insert(room.room_id().to_owned(), read);
        let online = matches!(active.sync.state().get(), State::Running);
        // Also with a connection: the answer can take half a minute, and the app can lock or end before it's there.
        active.reads.save(&active.client).await;
        if !counted {
            return;
        }
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let only = BTreeSet::from([room.room_id().to_owned()]);
        active.spawn(async move {
            // Most of the time the server's word is there by then, and the list with it.
            if online {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            let Some(active) = account.upgrade() else {
                return;
            };
            if active.reads.all().is_empty() {
                return;
            }
            // Not all chats once more: this happens with every message that is read.
            if let Ok(list) = rooms::list(&active, Some(&only)).await {
                engine.emit("rooms.list", list);
            }
        });
    }

    /// Whether the server heard of it. When it can't be reached, it hears of it later. What it
    /// refuses is forgotten.
    pub(crate) async fn heard(
        &self,
        active: &Active,
        room: &Room,
        event: &OwnedEventId,
        answer: Result<()>,
    ) -> Result<()> {
        // Or somebody started over, and the server takes it again once this device is approved.
        let later = answer
            .as_ref()
            .is_err_and(|error| error.is_for_now() || error.code == "device_not_approved");
        {
            let mut all = active.reads.all();
            // Otherwise more was read meanwhile.
            if let Some(read) = all.get_mut(room.room_id())
                && read.event == *event
            {
                if answer.is_ok() {
                    read.told = true;
                } else if !later {
                    all.remove(room.room_id());
                }
            }
        }
        active.reads.save(&active.client).await;
        if later { Ok(()) } else { answer }
    }

    /// On a bad line it can be that only this one answer got lost.
    pub(crate) fn tell_once_more(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            tokio::time::sleep(ONCE_MORE).await;
            if let Some(active) = account.upgrade()
                && matches!(active.sync.state().get(), State::Running)
            {
                engine.tell_what_was_read(&active).await;
            }
        });
    }

    pub(crate) async fn tell_what_was_read(&self, active: &Active) {
        let mut waiting = active.reads.all().clone();
        waiting.retain(|_, read| !read.told);
        let marks: BTreeMap<_, _> = waiting
            .keys()
            .map(|id| (id.clone(), active.reads.marks(id)))
            .collect();
        if waiting.is_empty() {
            return;
        }
        // Another device can have switched the receipts off meanwhile, and that comes with the first answers.
        // So does a mark that was made there after this.
        let mut hush = false;
        if waiting.values().any(|read| !read.quietly || read.marked) {
            // A server that says nothing could hold back just that.
            hush = !active.news.wait(&active.client).await;
            tokio::time::sleep(FIRST_NEWS).await;
        }
        let hush = hush || crate::aside::reads_in_silence(&active.client).await;
        let only: BTreeSet<_> = waiting.keys().cloned().collect();
        for (id, read) in waiting {
            // Each one can take a while, and they can have been switched off since.
            let is_hushed = |now: &Read| now.quietly;
            let hush = hush || active.reads.all().get(&id).is_some_and(is_hushed);
            let Read {
                event,
                quietly,
                marked,
                before,
                ..
            } = read;
            let Some(room) = active.client.get_room(&id) else {
                active.reads.all().remove(&id);
                active.reads.save(&active.client).await;
                continue;
            };
            let kind = if quietly || hush || self.reads_quietly(&room).await {
                ReceiptType::ReadPrivate
            } else {
                ReceiptType::Read
            };
            // Read further on another device meanwhile, and marked there after that.
            let now = known(&room);
            let marked = marked && (now == before || now.as_ref() == Some(&event));
            let answer = async {
                room.send_late_receipt(kind, event.clone()).await?;
                // A mark that was set since then, on another device as well, counts.
                if marked && marks.get(&id) == Some(&active.reads.marks(&id)) {
                    active.reads.flag(&room, false).await?;
                }
                Ok::<_, matrix_sdk::Error>(())
            };
            let answer = crate::error::soon(answer).await;
            let later = answer.as_ref().is_err_and(Error::is_for_now);
            if let Err(error) = self.heard(active, &room, &event, answer).await {
                tracing::warn!("The server doesn't want to know what was read: {error}");
            }
            if later {
                return;
            }
        }
        if let Ok(list) = rooms::list(active, Some(&only)).await {
            self.emit("rooms.list", list);
        }
    }
}
