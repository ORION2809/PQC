//! Which chats this user muted or put into the archive.
//!
//! The server keeps both for the account, and so it could mute a chat in the user's name: a message or
//! a call would come in, and nobody would hear of it. So the user signs which ones they are, as with
//! those whom they blocked. Each device keeps its own copy, and only the user's own word changes that.
//!
//! They also tell each other the same encrypted, and what only the account said is kept apart, as there.
//!
//! Whether others see what the user has read is written into the account too, for somebody who has lost their only
//! device.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, RwLock, atomic::Ordering},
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
const SEEN: &[u8] = b"nacre.aside.seen";
/// In the account, signed.
const KIND: &str = "io.github.orion2809.aside";
/// People sign what they say about a room. This is about many.
const NOWHERE: &str = "!aside:nacre";
/// Not again and again, if the server doesn't take it.
const SEND_AGAIN: Duration = Duration::from_secs(20);
const LONGEST: Duration = Duration::from_secs(60 * 60);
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
pub(crate) struct Since {
    on: bool,
    at: u64,
}

/// What the user's devices tell each other.
pub(crate) type Said = BTreeMap<String, Since>;

/// By what it is and the chat. What was ever set stays, so that every device knows what was said last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Marks(Said);

/// What only the account said.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Seen {
    marks: Marks,
    /// Whether another device has said all that it knows.
    told: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Book {
    /// What the user said here, or another device encrypted.
    marks: Marks,
    seen: Seen,
}

impl Book {
    /// What counts now.
    fn all(&self) -> Marks {
        let mut all = self.marks.clone();
        all.take_in(&self.seen.marks, right_now());
        all.0.remove(RECEIPTS_OFF);
        all
    }

    /// What the account says, or a device that only knows it from there.
    fn see(&mut self, signed: &Marks, now: u64) {
        self.seen.marks.take_in(signed, now);
        let (all, marks) = (self.all(), &self.marks);
        let counts = |name: &String, one: &Since| {
            all.0.get(name) == Some(one) && marks.0.get(name) != Some(one)
        };
        self.seen.marks.0.retain(|name, one| counts(name, one));
    }

    /// The user removed a device from here. What this one has seen by then stays, unless another one knows
    /// better.
    fn confirm(&mut self) {
        if !self.seen.told {
            self.marks = self.all();
        }
        self.seen.marks = Marks::default();
    }
}

/// On, once the user doesn't want others to see what they have read. That's only in the account.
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
pub(crate) type Account = (OwnedUserId, OwnedDeviceId);

/// To be called when an account is closed.
pub(crate) fn forget(account: &Account) {
    HELD.write().expect("not poisoned").remove(account);
}

pub(crate) fn account(client: &Client) -> Option<Account> {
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

async fn load(client: &Client) -> Result<Option<Book>> {
    let store = client.state_store();
    let Some(marks) = store.get_custom_value(KEY).await? else {
        return Ok(None);
    };
    let seen = store.get_custom_value(SEEN).await?;
    let seen = seen.map(|seen| serde_json::from_slice(&seen)).transpose()?;
    Ok(Some(Book {
        marks: serde_json::from_slice(&marks)?,
        seen: seen.unwrap_or_default(),
    }))
}

/// Returns what counts now.
async fn change(client: &Client, change: impl FnOnce(&mut Book)) -> Result<Marks> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let before = load(client).await?;
    let mut book = before.clone().unwrap_or_default();
    change(&mut book);
    let store = client.state_store();
    // Should the app be closed in between, something is only there twice.
    if before
        .as_ref()
        .is_none_or(|before| before.marks != book.marks)
    {
        let saved = serde_json::to_vec(&book.marks)?;
        store.set_custom_value(KEY, saved).await?;
    }
    if before.unwrap_or_default().seen != book.seen {
        let saved = serde_json::to_vec(&book.seen)?;
        store.set_custom_value(SEEN, saved).await?;
    }
    let marks = book.all();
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
    change(client, |book| book.marks.take_in(&before, right_now())).await?;
    Ok(())
}

/// The user says so. Their other devices hear of it as soon as the server does.
pub(crate) async fn set(active: &Active, room: &RoomId, what: What, on: bool) -> Result<()> {
    // Before it as well, should the app be closed in between.
    own::note_lists(&active.client).await?;
    change(&active.client, |book| {
        // What counts can be what the account said.
        let mut all = book.all();
        all.say(room, what, on, right_now());
        let name = name(room, what);
        if let Some(one) = all.0.get(&name) {
            book.marks.0.insert(name, *one);
        }
    })
    .await?;
    own::tell_about_lists(&active.client).await?;
    active.aside.notify_one();
    Ok(())
}

/// What the account has.
#[derive(Default)]
struct There {
    /// If this user signed it.
    signed: Option<Marks>,
    /// Nobody can tell whose it is, for example because the user has started over since.
    unsigned: Option<Marks>,
}

async fn there(client: &Client) -> Result<There> {
    let kind = GlobalAccountDataEventType::from(KIND);
    let Some(content) = client.account().fetch_account_data(kind).await? else {
        return Ok(There::default());
    };
    let content: Value = content.deserialize_as_unchecked()?;
    let (Some(words), Some(signature), Some(own)) = (
        content["words"].as_str(),
        content["signature"].as_str(),
        client.user_id(),
    ) else {
        return Ok(There::default());
    };
    let place = RoomId::parse(NOWHERE).expect("this is one");
    let encryption = client.encryption();
    let marks = serde_json::from_str(words).ok();
    Ok(
        match encryption.are_words_of(own, &place, words, signature).await {
            true => There {
                signed: marks,
                unsigned: None,
            },
            false => There {
                signed: None,
                unsigned: marks,
            },
        },
    )
}

/// All of it, for another device of this user. First what the user said, then what only the account said.
pub(crate) async fn all(client: &Client) -> Result<(Said, Said)> {
    let book = load(client).await?.unwrap_or_default();
    Ok((book.marks.0, book.seen.marks.0))
}

/// The user has just removed a device from here.
pub(crate) async fn confirm(active: &Active) -> Result<()> {
    change(&active.client, Book::confirm).await?;
    active.aside_is_new.store(true, Ordering::Relaxed);
    active.aside.notify_one();
    Ok(())
}

/// Another device of this user knows this, and some of it only from the account.
pub(crate) async fn hear(active: &Active, said: Said, seen: Said) -> Result<()> {
    let is_any_out = crate::devices::is_any_out(&active.client).await?;
    let before = load(&active.client).await?.unwrap_or_default().all();
    let marks = change(&active.client, |book| {
        book.marks.take_in(&Marks(said), right_now());
        if !is_any_out {
            book.see(&Marks(seen), right_now());
        }
        book.seen.told = true;
    })
    .await?;
    if marks != before {
        active.aside_is_new.store(true, Ordering::Relaxed);
        active.aside.notify_one();
    }
    Ok(())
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
    let There { signed, unsigned } = there(client).await?;
    let before = load(client).await?.unwrap_or_default().all();
    // Whoever has a device that was removed can go on signing this. The others say it encrypted then.
    let is_any_out = crate::devices::is_any_out(client).await?;
    let device = client.encryption().get_own_device().await?;
    let is_approved = device.is_some_and(|device| device.is_cross_signed_by_owner());
    let mut marks = change(client, |book| {
        if let Some(there) = signed.as_ref().filter(|_| !is_any_out) {
            book.see(there, right_now());
        } else if is_any_out && book.seen.told {
            book.seen.marks = Marks::default();
        }
    })
    .await?;
    let mut is_news = News {
        chats: marks != before,
        receipts: None,
    };
    // The devices tell each other that encrypted. From the account it's only for whoever has none that could, also
    // if nobody can tell any more that it was the user's choice: with it others can only see less.
    let sees_nothing = signed
        .as_ref()
        .or(unsigned.as_ref())
        .and_then(|marks| marks.0.get(RECEIPTS_OFF))
        .is_some_and(|off| off.on);
    let is_unknown = own::receipts(client).await?.is_none();
    if sees_nothing
        && is_unknown
        && is_approved
        && own::hear_receipts(client, false, LONG_AGO).await?
    {
        is_news.receipts = Some(false);
    }
    if let Some((on, at)) = own::receipts(client).await? {
        marks
            .0
            .insert(RECEIPTS_OFF.to_owned(), Since { on: !on, at });
    }
    if signed.as_ref() == Some(&marks) {
        return Ok((Done::Same, is_news));
    }
    if signed.is_none() && marks.0.is_empty() {
        // Until this device is approved it can't tell whose words the server has.
        let done = if is_approved { Done::Same } else { Done::Later };
        return Ok((done, is_news));
    }
    // Another device signed something else, so it may have missed what this one said, and won't believe the
    // account either.
    if is_any_out && signed.is_some() {
        own::tell_about_lists(client).await?;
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
        let mut approved = active.client.encryption().verification_state();
        active.spawn(async move {
            let mut pause = SEND_AGAIN;
            loop {
                let Some(active) = weak.upgrade() else { return };
                let settled = settle(&active.client).await;
                if let Ok((_, news)) = &settled
                    && let Some(on) = news.receipts
                {
                    engine.emit("account.receipts", json!({ "on": on }));
                }
                let is_heard = active.aside_is_new.swap(false, Ordering::Relaxed);
                if (is_heard || settled.as_ref().is_ok_and(|(_, news)| news.chats))
                    && let Ok(list) = rooms::room_list(&active).await
                {
                    engine.emit("rooms.list", list);
                }
                drop(active);
                let wait = match settled {
                    Ok((Done::Same, _)) => {
                        pause = SEND_AGAIN;
                        Duration::MAX
                    }
                    Ok((Done::Sent, _)) => {
                        // Not again at once, whatever the server answers to that. Whoever has a removed
                        // device, or an older app, could go on writing something else.
                        let _ = tokio::time::timeout(pause, said.notified()).await;
                        pause = LONGEST.min(pause * 2);
                        continue;
                    }
                    Ok((Done::Later, _)) => TRY_AGAIN,
                    Err(error) => {
                        tracing::warn!("The server wasn't asked which chats are muted: {error}");
                        TRY_AGAIN
                    }
                };
                let anything = async {
                    tokio::select! {
                        _ = said.notified() => {},
                        _ = news.notified() => {},
                        // Somebody has just approved this device.
                        Some(_) = approved.next() => {},
                    }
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

    #[test]
    fn what_only_the_account_said_ends_with_a_removal() {
        let one = room_id!("!one:x");
        let mut phone = Marks::default();
        phone.say(one, What::Muted, false, 90);
        phone.say(one, What::Archived, true, 100);
        let mut forged = phone.clone();
        forged.say(one, What::Muted, true, 200);
        forged.say(one, What::Archived, false, 200);
        let mut laptop = Book::default();
        laptop.marks.take_in(&phone, 150);
        laptop.seen.told = true;
        laptop.see(&forged, 300);
        assert!(laptop.all().is(one, What::Muted) && !laptop.all().is(one, What::Archived));
        assert_eq!(laptop.marks, phone, "the others are told only this");
        laptop.confirm();
        assert_eq!(laptop.all(), phone);
        // Nobody else can say it to whoever has only this one left.
        let mut only = Book::default();
        only.see(&phone, 300);
        assert!(only.marks == Marks::default() && only.all() == phone);
        only.confirm();
        assert_eq!(only.marks, phone);
    }
}
