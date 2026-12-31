//! Which chats this user muted or put into the archive.
//!
//! The server keeps both for the account, and so it could mute a chat in the user's name: a message or
//! a call would come in, and nobody would hear of it. So the user signs which ones they are, as with
//! those whom they blocked. Each device keeps its own copy, and only the user's own word changes that.
//!
//! Whether others see what the user has read is kept here too, for somebody who has lost their only device.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, RwLock},
    time::Duration,
};

use matrix_sdk::{
    Client, Room,
    notification_settings::RoomNotificationMode,
    ruma::{
        OwnedDeviceId, OwnedUserId, RoomId,
        events::{AnyGlobalAccountDataEvent, GlobalAccountDataEventType},
        serde::Raw,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use crate::{Active, Engine, Result, let_in::right_now, own, rooms};

const KEY: &[u8] = b"nacre.aside";
/// In the account, signed.
const KIND: &str = "io.github.orion2809.aside";
/// People sign what they say about a room. This is about many.
const NOWHERE: &str = "!aside:nacre";
/// Not again and again, if the server doesn't take it.
const SEND_AGAIN: Duration = Duration::from_secs(20);
/// When there was no connection, or this device can't sign yet.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// Clocks differ so much at most.
const AHEAD: u64 = 10 * 60 * 1000;
/// More than anybody has.
const MOST: usize = 10_000;
/// Before anything that was signed.
const LONG_AGO: u64 = 1;

#[derive(Clone, Copy, Debug)]
pub(crate) enum What {
    Muted,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Since {
    on: bool,
    at: u64,
}

/// By what it is and the chat. What was ever set stays, so that every device knows what was said last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Marks(BTreeMap<String, Since>);

/// On, once the user doesn't want others to see what they have read.
const RECEIPTS_OFF: &str = "receipts off";

fn name(room: &RoomId, what: What) -> String {
    match what {
        What::Muted => format!("muted {room}"),
        What::Archived => format!("archived {room}"),
    }
}

impl Marks {
    fn is(&self, room: &RoomId, what: What) -> bool {
        self.0.get(&name(room, what)).is_some_and(|one| one.on)
    }

    fn say(&mut self, room: &RoomId, what: What, on: bool, now: u64) {
        self.say_it(name(room, what), on, now);
    }

    fn say_it(&mut self, what: String, on: bool, now: u64) {
        let known = self.0.get(&what).copied();
        if known.is_some_and(|known| known.on == on) || known.is_none() && !on {
            return;
        }
        let known = known.filter(|known| known.at <= now.saturating_add(AHEAD));
        let at = known.map_or(now, |known| now.max(known.at.saturating_add(1)));
        self.0.insert(what, Since { on, at });
    }

    /// What was said last counts, and nothing from a time to come. At the same moment on two devices:
    /// rather heard.
    fn take_in(&mut self, others: &Self, now: u64) {
        let counts = |one: &&Since| one.at <= now.saturating_add(AHEAD);
        for (name, one) in &others.0 {
            let known = self.0.get(name).filter(counts);
            if self.0.len() >= MOST && !self.0.contains_key(name) {
                continue;
            }
            if counts(&one) && known.is_none_or(|known| (known.at, !known.on) < (one.at, !one.on)) {
                self.0.insert(name.clone(), *one);
            }
        }
    }
}

/// Of each account that is open, so that the list of chats needn't ask the disk for each of them.
static HELD: LazyLock<RwLock<HashMap<Account, Marks>>> = LazyLock::new(Default::default);
type Account = (OwnedUserId, OwnedDeviceId);

/// To be called when an account is closed.
pub(crate) fn forget(client: &Client) {
    if let Some(account) = account(client) {
        HELD.write().expect("not poisoned").remove(&account);
    }
}

fn account(client: &Client) -> Option<Account> {
    Some((client.user_id()?.to_owned(), client.device_id()?.to_owned()))
}

pub(crate) fn is(room: &Room, what: What) -> bool {
    let Some(account) = account(&room.client()) else {
        return false;
    };
    let held = HELD.read().expect("not poisoned");
    let marks = held.get(&account);
    marks.is_some_and(|marks| marks.is(room.room_id(), what))
}

async fn load(client: &Client) -> Result<Option<Marks>> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?)
}

async fn change(client: &Client, change: impl FnOnce(&mut Marks)) -> Result<Marks> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let before = load(client).await?;
    let mut marks = before.clone().unwrap_or_default();
    change(&mut marks);
    if before.as_ref() != Some(&marks) {
        let saved = serde_json::to_vec(&marks)?;
        client.state_store().set_custom_value(KEY, saved).await?;
    }
    if let Some(account) = account(client) {
        let mut held = HELD.write().expect("not poisoned");
        held.insert(account, marks.clone());
    }
    Ok(marks)
}

/// To be called when an account is opened, before any news come.
pub(crate) async fn start(client: &Client) -> Result<()> {
    let is_new = load(client).await?.is_none();
    let mut before = Marks::default();
    if is_new {
        // From before this was signed. A device that has just signed in has no chats yet.
        for room in client.joined_rooms() {
            let tags = room.tags().await?.unwrap_or_default();
            let mode = room.cached_user_defined_notification_mode();
            let muted = mode == Some(RoomNotificationMode::Mute);
            before.say(room.room_id(), What::Muted, muted, LONG_AGO);
            let archived = tags.contains_key(&rooms::archived());
            before.say(room.room_id(), What::Archived, archived, LONG_AGO);
        }
    }
    if let Some((on, at)) = own::receipts(client).await? {
        before.say_it(RECEIPTS_OFF.to_owned(), !on, at);
    }
    change(client, |marks| marks.take_in(&before, right_now())).await?;
    Ok(())
}

/// The user chose whether others see what they have read.
pub(crate) async fn set_receipts(active: &Active, on: bool) -> Result<()> {
    change(&active.client, |marks| {
        marks.say_it(RECEIPTS_OFF.to_owned(), !on, right_now())
    })
    .await?;
    active.aside.notify_one();
    Ok(())
}

/// The user says so. Their other devices hear of it as soon as the server does.
pub(crate) async fn set(active: &Active, room: &RoomId, what: What, on: bool) -> Result<()> {
    change(&active.client, |marks| {
        marks.say(room, what, on, right_now())
    })
    .await?;
    active.aside.notify_one();
    Ok(())
}

/// What the account has, if this user signed it.
async fn there(client: &Client) -> Result<Option<Marks>> {
    let kind = GlobalAccountDataEventType::from(KIND);
    let Some(content) = client.account().fetch_account_data(kind).await? else {
        return Ok(None);
    };
    let content: Value = content.deserialize_as_unchecked()?;
    let (Some(words), Some(signature), Some(own)) = (
        content["words"].as_str(),
        content["signature"].as_str(),
        client.user_id(),
    ) else {
        return Ok(None);
    };
    let place = RoomId::parse(NOWHERE).expect("this is one");
    let encryption = client.encryption();
    if !encryption.are_words_of(own, &place, words, signature).await {
        return Ok(None);
    }
    Ok(serde_json::from_str(words).ok())
}

/// What the page has to hear about.
struct News {
    chats: bool,
    receipts: Option<bool>,
}

enum Done {
    Same,
    Sent,
    /// This device can't sign yet.
    Later,
}

/// Take what the user's other devices said, and see that the server has the same.
async fn settle(client: &Client) -> Result<(Done, News)> {
    let there = there(client).await?;
    let before = load(client).await?.unwrap_or_default();
    let marks = change(client, |marks| {
        if let Some(there) = &there {
            marks.take_in(there, right_now());
        }
    })
    .await?;
    let mut is_news = News {
        chats: marks != before,
        receipts: None,
    };
    if let Some(off) = marks.0.get(RECEIPTS_OFF)
        && own::hear_receipts(client, !off.on, off.at).await?
    {
        is_news.receipts = Some(!off.on);
    }
    if there.as_ref() == Some(&marks) || there.is_none() && marks.0.is_empty() {
        return Ok((Done::Same, is_news));
    }
    let words = serde_json::to_string(&marks)?;
    let place = RoomId::parse(NOWHERE).expect("this is one");
    let Some(signature) = client.encryption().sign_words(&place, &words).await else {
        return Ok((Done::Later, is_news));
    };
    let content = json!({ "words": words, "signature": signature });
    let content = Raw::new(&content)?.cast_unchecked();
    let kind = GlobalAccountDataEventType::from(KIND);
    client.account().set_account_data_raw(kind, content).await?;
    Ok((Done::Sent, is_news))
}

impl Engine {
    pub(crate) fn watch_aside(&self, active: &Arc<Active>) {
        let news = Arc::new(Notify::new());
        let heard = news.clone();
        let on_news = move |event: Raw<AnyGlobalAccountDataEvent>| {
            let kind = event.get_field::<String>("type").ok().flatten();
            if kind.as_deref() == Some(KIND) {
                heard.notify_one();
            }
            async {}
        };
        active.client.add_event_handler(on_news);
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        let said = active.aside.clone();
        active.spawn(async move {
            loop {
                let Some(active) = weak.upgrade() else { return };
                let settled = settle(&active.client).await;
                if let Ok((_, news)) = &settled
                    && let Some(on) = news.receipts
                {
                    engine.emit("account.receipts", json!({ "on": on }));
                }
                if settled.as_ref().is_ok_and(|(_, news)| news.chats)
                    && let Ok(list) = rooms::room_list(&active).await
                {
                    engine.emit("rooms.list", list);
                }
                drop(active);
                let wait = match settled {
                    Ok((Done::Same, _)) => Duration::MAX,
                    Ok((Done::Sent, _)) => {
                        // Not again at once, whatever the server answers to that.
                        let _ = tokio::time::timeout(SEND_AGAIN, said.notified()).await;
                        continue;
                    }
                    Ok((Done::Later, _)) => TRY_AGAIN,
                    Err(error) => {
                        tracing::warn!("The server wasn't asked which chats are muted: {error}");
                        TRY_AGAIN
                    }
                };
                let anything = async {
                    tokio::select! { _ = said.notified() => {}, _ = news.notified() => {} }
                };
                let _ = tokio::time::timeout(wait, anything).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::room_id;

    use super::*;

    #[test]
    fn what_was_said_last_counts() {
        let (one, now) = (room_id!("!one:x"), 1_000_000);
        let mut phone = Marks::default();
        phone.say(one, What::Muted, true, now);
        assert!(phone.is(one, What::Muted) && !phone.is(one, What::Archived));
        let mut laptop = phone.clone();
        laptop.say(one, What::Muted, false, now + 5);
        phone.take_in(&laptop, now + 6);
        assert!(!phone.is(one, What::Muted));
        // The server shows an older one once more, or one from a time to come.
        let mut old = Marks::default();
        old.say(one, What::Muted, true, now);
        phone.take_in(&old, now + 7);
        assert!(!phone.is(one, What::Muted));
        let mut later = Marks::default();
        later.say(one, What::Muted, true, now + 2 * AHEAD);
        phone.take_in(&later, now + 7);
        assert!(!phone.is(one, What::Muted));
        // That nothing was ever set is no word.
        let mut nothing = Marks::default();
        nothing.say(one, What::Archived, false, now);
        assert_eq!(nothing, Marks::default());
    }
}
