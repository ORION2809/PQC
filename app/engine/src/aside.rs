//! Which chats this user muted or put into the archive.
//!
//! The server keeps both for the account, and so it could mute a chat in the user's name: a message or
//! a call would come in, and nobody would hear of it. So the user signs which ones they are, as with
//! those whom they blocked. Each device keeps its own copy, and only the user's own word changes that.
//!
//! They also tell each other the same encrypted, see [`crate::lists`].
//!
//! Whether others see what the user has read is kept here too, for somebody who has lost their only device.

use std::{
    collections::HashMap,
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
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use crate::{
    Active, Engine, Result, clock,
    let_in::right_now,
    lists::{Book, Doubts, Hearsay, LONG_AGO, List, Since},
    own, rooms,
};

const KEY: &[u8] = b"nacre.aside";
/// Where the choice about receipts stood before.
const RECEIPTS: &[u8] = b"nacre.own.receipts";
/// The same with who told this device. The other one is from before that was noted.
const HEARD: &[u8] = b"nacre.aside.heard";
/// In the account, signed.
const KIND: &str = "io.github.orion2809.aside";
/// People sign what they say about a room. This is about many.
const NOWHERE: &str = "!aside:nacre";
/// Not again and again, if the server doesn't take it.
const SEND_AGAIN: Duration = Duration::from_secs(20);
const LONGEST: Duration = Duration::from_secs(60 * 60);
/// When there was no connection, or this device can't sign yet.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// Before it looks again whether the list of chats is here.
const SOON: Duration = Duration::from_secs(5);
/// More than anybody has.
const MOST: usize = 10_000;
/// So often before the pauses get longer.
const AT_FIRST: u32 = 5;

#[derive(Clone, Copy, Debug)]
pub(crate) enum What {
    Muted,
    Archived,
}

/// On, once the user doesn't want others to see what they have read.
const RECEIPTS_OFF: &str = "receipts off";

/// Whatever is no such name stands nowhere, and nobody could take it out.
fn is_name(what: &str) -> bool {
    let room = ["muted ", "archived "]
        .iter()
        .find_map(|kind| what.strip_prefix(kind));
    what == RECEIPTS_OFF || room.is_some_and(|room| RoomId::parse(room).is_ok())
}

fn name(room: &RoomId, what: What) -> String {
    match what {
        What::Muted => format!("muted {room}"),
        What::Archived => format!("archived {room}"),
    }
}

/// At the same moment on two devices: rather heard.
fn nothing() -> Book {
    Book::new(false, MOST)
}

/// Of each account that is open, so that the list of chats needn't ask the disk for each of them.
static HELD: LazyLock<RwLock<HashMap<Account, List>>> = LazyLock::new(Default::default);
pub(crate) type Account = (OwnedUserId, OwnedDeviceId);

/// To be called when an account is closed.
pub(crate) fn forget(account: &Account) {
    OURS.write().expect("not poisoned").remove(account);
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
    let mark = marks.and_then(|marks| marks.get(&name(room.room_id(), what)));
    mark.is_some_and(|mark| mark.on)
}

/// Of each account that is open, whether every rule of the server's that mutes a chat is one that these lists know.
/// Devices with an app from before them have only the rules, and one that has just signed in would take all of theirs
/// away.
static OURS: LazyLock<RwLock<HashMap<Account, bool>>> = LazyLock::new(Default::default);
const RULES_ARE_OURS: &[u8] = b"nacre.aside.rules";

/// Whether a rule that mutes this chat counts for nothing, because this user's devices say that it isn't muted.
pub(crate) fn rule_is_wrong(room: &Room) -> bool {
    let Some(account) = account(&room.client()) else {
        return false;
    };
    if OURS.read().expect("not poisoned").get(&account) == Some(&true) {
        return true;
    }
    let held = HELD.read().expect("not poisoned");
    let marks = held.get(&account);
    marks.is_some_and(|marks| marks.contains_key(&name(room.room_id(), What::Muted)))
}

/// Whether the user hears nothing of this chat. Nobody may be told that it isn't muted while a rule still mutes it.
pub(crate) fn is_muted(room: &Room) -> bool {
    let by_rule = room.cached_user_defined_notification_mode() == Some(RoomNotificationMode::Mute);
    is(room, What::Muted) || by_rule && !rule_is_wrong(room)
}

fn note_ours(client: &Client, ours: bool) {
    if let Some(account) = account(client) {
        OURS.write().expect("not poisoned").insert(account, ours);
    }
}

async fn are_ours(client: &Client) -> Result<Option<bool>> {
    let ours = client
        .state_store()
        .get_custom_value(RULES_ARE_OURS)
        .await?;
    Ok(ours.and_then(|ours| serde_json::from_slice(&ours).ok()))
}

async fn set_ours(client: &Client, ours: bool) -> Result<()> {
    let store = client.state_store();
    store
        .set_custom_value(RULES_ARE_OURS, serde_json::to_vec(&ours)?)
        .await?;
    note_ours(client, ours);
    Ok(())
}

/// Once, as soon as this device is approved and knows its chats and what the others signed. Returns whether it's known.
async fn look_at_rules(client: &Client, marks: &List) -> Result<bool> {
    if are_ours(client).await?.is_some() {
        return Ok(true);
    }
    if !rooms::has_list_come(client).await {
        return Ok(false);
    }
    let rules = client.notification_settings().await;
    let mut ours = true;
    // The rules are all here with the first list, and the chats come one after the other.
    for id in rules.get_rooms_with_user_defined_rules(None).await {
        let Ok(id) = RoomId::parse(&id) else {
            continue;
        };
        let id = &*id;
        ours &= marks.contains_key(&name(id, What::Muted))
            || rules.get_user_defined_room_notification_mode(id).await
                != Some(RoomNotificationMode::Mute);
    }
    set_ours(client, ours).await?;
    Ok(true)
}

async fn load(client: &Client) -> Result<Option<Book>> {
    let store = client.state_store();
    if let Some(book) = store.get_custom_value(HEARD).await? {
        return Ok(Some(serde_json::from_slice(&book)?));
    }
    let Some(before) = store.get_custom_value(KEY).await? else {
        return Ok(None);
    };
    let mut book = nothing();
    for (name, since) in serde_json::from_slice::<List>(&before)? {
        book.set(&name, since);
    }
    Ok(Some(book))
}

/// Returns what counts now.
async fn change(client: &Client, change: impl FnOnce(&mut Book)) -> Result<List> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let before = load(client).await?;
    let mut book = before.clone().unwrap_or_else(nothing);
    if let Some(now) = clock::there_for_sure() {
        book.settle_clock(now);
    }
    change(&mut book);
    if before.as_ref() != Some(&book) {
        let saved = serde_json::to_vec(&book)?;
        client.state_store().set_custom_value(HEARD, saved).await?;
    }
    let marks = book.list(clock::heard_at());
    if let Some(account) = account(client) {
        let mut held = HELD.write().expect("not poisoned");
        held.insert(account, marks.clone());
    }
    Ok(marks)
}

/// To be called when an account is opened, before any news come.
pub(crate) async fn start(client: &Client) -> Result<()> {
    let is_new = load(client).await?.is_none();
    if let Some(ours) = are_ours(client).await? {
        note_ours(client, ours);
    }
    let mut before = Vec::new();
    let mut has_rules = false;
    if is_new {
        // From before this was signed. A device that has just signed in has no chats yet.
        // The rules themselves: what is noted with each chat can be from before the last change.
        let rules = client.notification_settings().await;
        let rooms = client.joined_rooms();
        has_rules = !rooms.is_empty();
        for room in rooms {
            let tags = room.tags().await?.unwrap_or_default();
            let mode = rules.get_user_defined_room_notification_mode(room.room_id());
            let mode = mode.await;
            if mode == Some(RoomNotificationMode::Mute) {
                before.push(name(room.room_id(), What::Muted));
            }
            if tags.contains_key(&rooms::archived()) {
                before.push(name(room.room_id(), What::Archived));
            }
        }
    }
    #[derive(Deserialize)]
    struct Receipts {
        on: bool,
        at: u64,
    }
    let receipts = client.state_store().get_custom_value(RECEIPTS).await?;
    let receipts = receipts.and_then(|said| serde_json::from_slice::<Receipts>(&said).ok());
    change(client, |book| {
        for name in &before {
            book.say(name, true, LONG_AGO, clock::heard_at());
        }
        if let Some(Receipts { on, at }) = receipts
            && !book.knows().contains(RECEIPTS_OFF)
        {
            book.set(RECEIPTS_OFF, Since { on: !on, at });
        }
    })
    .await?;
    // After the list, or the rules would go by an empty one if that couldn't be saved.
    if has_rules {
        set_ours(client, true).await?;
    }
    Ok(())
}

/// The user says so. Their other devices hear of it as soon as the server does.
pub(crate) async fn set(active: &Active, room: &RoomId, what: What, on: bool) -> Result<()> {
    // A chat that only the server's rule mutes stands in no list yet, and would stay muted.
    let room_here = active.client.get_room(room);
    let by_rule = !on && matches!(what, What::Muted) && room_here.is_some_and(|one| is_muted(&one));
    set_it(active, name(room, what), on, by_rule).await
}

/// Whether others see what the user has read.
pub(crate) async fn set_receipts(active: &Active, on: bool) -> Result<()> {
    set_it(active, RECEIPTS_OFF.to_owned(), !on, false).await
}

/// Nothing if nobody has said it on any device yet.
pub(crate) async fn receipts(client: &Client) -> Result<Option<bool>> {
    let book = load(client).await?.unwrap_or_else(nothing);
    Ok(receipts_in(&book.list(clock::heard_at())))
}

/// Whether nobody else may hear what the user has read. Another device can have switched that off, and a new one hasn't
/// heard it yet.
pub(crate) async fn reads_in_silence(client: &Client) -> bool {
    match receipts(client).await {
        Ok(Some(on)) => !on,
        Ok(None) => crate::own::is_being_told(client).await.unwrap_or(true),
        Err(_) => true,
    }
}

fn receipts_in(marks: &List) -> Option<bool> {
    marks.get(RECEIPTS_OFF).map(|off| !off.on)
}

/// For devices with an app from before this stood in the lists: whether they're on, and since when.
pub(crate) fn receipts_said_here(said: &List) -> Option<(bool, u64)> {
    said.get(RECEIPTS_OFF).map(|off| (!off.on, off.at))
}

/// What such a device says.
pub(crate) async fn hear_receipts(active: &Active, by: &str, on: bool, at: u64) -> Result<()> {
    let said = List::from([(RECEIPTS_OFF.to_owned(), Since { on: !on, at })]);
    hear(active, by, &said, &Hearsay::new()).await
}

/// What is off and stands nowhere is written down only if it `counts`.
async fn set_it(active: &Active, name: String, on: bool, counts: bool) -> Result<()> {
    // Before it as well, should the app be closed in between.
    own::note_lists(&active.client).await?;
    change(&active.client, |book| {
        book.say(&name, on, right_now(), clock::heard_at());
        if counts && !book.list(clock::heard_at()).contains_key(&name) {
            let at = right_now();
            book.set(&name, Since { on, at });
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
    signed: Option<List>,
    /// Nobody can tell whose it is, for example because the user has started over since.
    unsigned: Option<List>,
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

/// For another device of this user. First what the user said here, then what this device only heard.
pub(crate) async fn all(client: &Client) -> Result<(List, Hearsay)> {
    let book = load(client).await?.unwrap_or_else(nothing);
    Ok(book.to_tell(clock::heard_at()))
}

/// Another device of this user says this.
pub(crate) async fn hear(active: &Active, by: &str, said: &List, hearsay: &Hearsay) -> Result<()> {
    let doubts = crate::devices::doubts(&active.client).await?;
    let now = clock::heard_at();
    let said: List = said
        .iter()
        .filter(|(what, _)| is_name(what))
        .map(|(what, one)| (what.clone(), *one))
        .collect();
    let hearsay: Hearsay = hearsay
        .iter()
        .filter(|(what, _)| is_name(what))
        .map(|(what, one)| (what.clone(), one.clone()))
        .collect();
    change_and_say(active, |book| book.hear(by, &said, &hearsay, &doubts, now)).await
}

/// A device was removed, by the user on this one (`is_here`) or on another one.
pub(crate) async fn doubt(active: &Active, doubts: &Doubts, is_here: bool) -> Result<()> {
    change_and_say(active, |book| {
        // Rather heard than muted, if nobody is left who says so. And rather nothing said about what was read.
        let unclear = book.doubt(doubts, clock::heard_at());
        if unclear.iter().any(|what| what == RECEIPTS_OFF) {
            book.say(RECEIPTS_OFF, true, right_now(), clock::heard_at());
        }
        if is_here {
            book.confirm(clock::heard_at());
        }
    })
    .await?;
    active.aside.notify_one();
    Ok(())
}

async fn change_and_say(active: &Active, how: impl FnOnce(&mut Book)) -> Result<()> {
    let client = &active.client;
    let before = load(client)
        .await?
        .unwrap_or_else(nothing)
        .list(clock::heard_at());
    if change(client, how).await? != before {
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
///
/// `is_removing` if the user is just removing a device here. Until that's done, what the account has counts.
async fn settle(client: &Client, is_removing: bool) -> Result<(Done, News)> {
    // It couldn't be saved when the account was opened, and what stood there before is known only to that.
    if load(client).await?.is_none() {
        start(client).await?;
    }
    let There { signed, unsigned } = there(client).await?;
    let before = load(client).await?.unwrap_or_else(nothing);
    let before = before.list(clock::heard_at());
    // Whoever has a device that was removed can go on signing this. The others say it encrypted then.
    let is_any_out = crate::devices::is_any_out(client).await?
        || !is_removing && !crate::devices::on_their_way_out(client).await?.is_empty();
    let device = client.encryption().get_own_device().await?;
    let is_approved = device.is_some_and(|device| device.is_cross_signed_by_owner());
    let heard_at = clock::heard_at();
    // The old identity is gone, and with it whoever could say that this was the user's choice. The server can
    // only make others see less with it.
    let unsigned = signed.as_ref().or(unsigned.as_ref());
    let sees_nothing =
        is_approved && unsigned.is_some_and(|marks| receipts_in(marks) == Some(false));
    if let Some(signed) = signed.as_ref().filter(|_| is_any_out) {
        let (often, pause) = own::HEAR_IT_FIRST;
        for _ in 0..often {
            let here = load(client).await?.unwrap_or_else(nothing);
            if !own::says_newer(signed, &here.list(clock::heard_at())) {
                break;
            }
            tokio::time::sleep(pause).await;
        }
    }
    let is_back = own::is_back_after_long(client).await;
    let marks = change(client, |book| {
        if let Some(there) = signed.as_ref().filter(|_| !is_any_out) {
            book.see(there, heard_at);
        }
        if sees_nothing && !book.knows().contains(RECEIPTS_OFF) {
            book.say(RECEIPTS_OFF, true, LONG_AGO, clock::heard_at());
        }
        // Said on another device while this one was away. To believe it only hides more.
        let off = signed.as_ref().filter(|_| is_back);
        let off = off.and_then(|there| there.get(RECEIPTS_OFF).copied());
        if let Some(off) = off.filter(|off| off.on && off.at <= heard_at) {
            let here = book.list(heard_at).get(RECEIPTS_OFF).copied();
            if here.is_none_or(|here| here.at < off.at) {
                book.say(RECEIPTS_OFF, true, off.at, heard_at);
            }
        }
    })
    .await?;
    let is_news = News {
        chats: marks != before,
        receipts: receipts_in(&marks).filter(|now| receipts_in(&before) != Some(*now)),
    };
    if signed.as_ref() == Some(&marks) {
        return Ok((Done::Same, is_news));
    }
    if signed.is_none() && marks.is_empty() {
        // Until this device is approved it can't tell whose words the server has.
        let done = if is_approved { Done::Same } else { Done::Later };
        return Ok((done, is_news));
    }
    // Another device signed something else, so it may have missed what this one said, and won't believe the
    // account either.
    if is_any_out && signed.is_some() {
        own::tell_about_lists_again(client).await?;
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

/// Before a device is removed: what it signed doesn't count any more then, nor what any other one did.
pub(crate) async fn take_in_note(active: &Active) {
    match settle(&active.client, true).await {
        // The page hears it from the watcher.
        Ok((_, news)) if news.chats || news.receipts.is_some() => {
            active.aside_is_new.store(true, Ordering::Relaxed);
            active.aside.notify_one();
        }
        Ok(_) => (),
        Err(error) => {
            tracing::warn!(
                "The list in the account wasn't read before a device was removed: {error}"
            );
        }
    }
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
            let mut sent = 0;
            loop {
                let Some(active) = weak.upgrade() else { return };
                let settled = settle(&active.client, false).await;
                if let Ok((_, news)) = &settled
                    && let Some(on) = news.receipts
                {
                    engine.emit("account.receipts", json!({ "on": on }));
                }
                let is_heard = active.aside_is_new.swap(false, Ordering::Relaxed);
                if is_heard && let Ok(Some(on)) = receipts(&active.client).await {
                    engine.emit("account.receipts", json!({ "on": on }));
                }
                if (is_heard || settled.as_ref().is_ok_and(|(_, news)| news.chats))
                    && let Ok(list) = rooms::room_list(&active).await
                {
                    engine.emit("rooms.list", list);
                }
                let marks = load(&active.client).await.ok().flatten();
                let marks = marks.map(|book| book.list(clock::heard_at()));
                let knows_rules = match &settled {
                    Ok((Done::Same | Done::Sent, _)) => {
                        look_at_rules(&active.client, &marks.unwrap_or_default())
                            .await
                            .unwrap_or(false)
                    }
                    _ => true,
                };
                drop(active);
                let wait = match settled {
                    // Its chats may not be here yet.
                    Ok((Done::Same, _)) if !knows_rules => SOON,
                    Ok((Done::Same, _)) => {
                        sent = 0;
                        Duration::MAX
                    }
                    Ok((Done::Sent, _)) => {
                        // Not again at once, whatever the server answers to that. Whoever has a removed
                        // device, or an older app, could go on writing something else.
                        let pause = SEND_AGAIN * 2_u32.pow(sent.max(AT_FIRST).min(13) - AT_FIRST);
                        sent += 1;
                        let _ = tokio::time::timeout(LONGEST.min(pause), said.notified()).await;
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
