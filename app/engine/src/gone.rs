//! Chats that go from the device for good.
//!
//! Whoever deletes a chat on one device wants it gone from the others too. The server can't be the
//! one who says so: this device may have the only copy of what was said, and the server could take
//! it away at will. So the device tells the others itself, encrypted, and only a word from another
//! approved device of the same person counts.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomState, ToDeviceMessage,
    deserialized_responses::TimelineEvent,
    ruma::{
        OwnedEventId, OwnedRoomId,
        api::client::membership::{forget_room, joined_rooms},
        events::{room::message::RoomMessageEventContent, tag::TagName},
        serde::Raw,
    },
    send_queue::{LocalEcho, LocalEchoContent},
};
use matrix_sdk_base::crypto::olm::WRITTEN;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Active, Engine, Error, Result,
    aside::{self, What},
    clock::{to_sign, words_until},
    disappearing::{internal, is_deleted, sane},
    rooms, trust,
};

const EVENT: &str = "io.github.orion2809.chat_deleted";
pub(crate) const STORE_KEY: &[u8] = b"nacre.gone";
const MOST_GONE: usize = 5000;
pub(crate) const BEFORE_KEY: &[u8] = b"nacre.gone_before";
const KEYS_LEFT: &[u8] = b"nacre.gone_keys_left";
/// The server's clock is known to about a second.
const CLOCKS_DIFFER: u64 = 10_000;
/// An answer that left the server before the chat was deleted can bring it back for a moment.
const LATE: u64 = 60 * 60 * 1000;
/// No word waits longer than this, whether it could be passed on or not.
const LONGEST: u64 = 90 * 24 * 60 * 60 * 1000;
/// For so long the person's other devices can still ask what was deleted while they were away.
const REMEMBERED: u64 = 400 * 24 * 60 * 60 * 1000;

/// The server hasn't taken this person out yet.
const NOT_YET: u64 = u64::MAX;
/// For apps from before 1 January 2027, which tried so often. Now it goes by [`TRIED`], because a server that refuses
/// just this could use them up in a minute.
const TRIES: u8 = 20;
/// For so long it goes on, if another device can't be told.
const TRIED: u64 = 30 * 24 * 60 * 60 * 1000;
/// The word is repeated after these times, in milliseconds. An app that is closed right when it
/// gets the word doesn't get it from the server a second time, and keeps the chat for good.
const REPEAT: [u64; 2] = [25 * 1000, 10 * 60 * 1000];

/// A chat that this person deleted, here or on another device.
#[derive(Clone, Serialize, Deserialize)]
struct Gone {
    /// When they did, in milliseconds since 1970.
    at: u64,
    /// When they said so first. Until the server has heard it, it's said anew.
    #[serde(default)]
    since: u64,
    /// When this device heard of it from another one. That can be long after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard: Option<u64>,
    /// The other devices don't know yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tell: Option<u8>,
    /// How often they were told.
    #[serde(default)]
    told: u8,
    /// Not told again before this time.
    #[serde(default)]
    next: u64,
    /// When it went from this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done: Option<u64>,
    /// The keys of its messages are in the backup on the server until this says so.
    #[serde(default)]
    unlocked: bool,
    /// The keys that this device had are gone. What came later isn't, see [`Active::forget_late_keys`].
    #[serde(default)]
    emptied: bool,
    /// Their names, until they're gone from the backup as well.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keys: Vec<String>,
    /// The others in the group have heard that this person goes, and write to them no more.
    #[serde(default)]
    announced: bool,
    /// The mark of the device that said it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    /// This device never had that chat. Maybe there is none of that name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    never_here: bool,
    /// It went as an invitation, or as a chat in which nothing was said. Nobody deleted any messages by that, and the
    /// server can make one device believe it of any chat. So nothing of it goes anywhere else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    had_nothing: bool,
    /// This person was asked back and is in it again, and the other devices haven't heard yet that it was deleted
    /// before that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    back: bool,
    /// Nobody has heard yet whether the server did it. If the app ends before that, it goes on at the next start. Not once
    /// the person has read that it didn't work, and goes on with that chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    goes_on: bool,
}

impl Gone {
    /// It's from another device, and nothing has been done here yet.
    fn is_news(&self) -> bool {
        self.tell.is_none() && self.done.is_none()
    }
}

/// By then an invitation is here that was sent together with a key.
const ASKED_BACK: Duration = Duration::from_secs(3 * 60);

/// Kept in the encrypted store.
#[derive(Default)]
pub(crate) struct GoneChats(tokio::sync::Mutex<()>);

#[derive(Serialize, Deserialize)]
struct Word {
    room: OwnedRoomId,
    /// When it was deleted, in milliseconds since 1970. What was said later is from another time.
    at: u64,
    /// See [`Gone::had_nothing`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    had_nothing: bool,
}

type All = BTreeMap<OwnedRoomId, Gone>;

async fn all(client: &Client) -> All {
    let mut all = for_sure(client).await.unwrap_or_default();
    all.retain(|_, one| !one.back);
    all
}

/// If it can't be read right now, it isn't empty: whoever changes it would forget all the others, and
/// what was deleted could come back.
async fn for_sure(client: &Client) -> Result<All> {
    let saved = client.state_store().get_custom_value(STORE_KEY).await?;
    let mut gone: All = match saved {
        Some(saved) => serde_json::from_slice(&saved)?,
        None => All::default(),
    };
    let now = crate::clock::surely_now();
    gone.retain(|_, one| one.counts(now));
    Ok(gone)
}

impl Gone {
    /// Whether it's still needed, or could come back.
    fn counts(&self, now: u64) -> bool {
        let one = self;
        if one.back {
            return one.tell.is_some() && now < one.at + LONGEST;
        }
        let done = one.done.is_some_and(|done| now > done + LATE);
        now < one.heard.unwrap_or(0).max(one.at) + LONGEST
            && (one.tell.is_some() || !done || !one.unlocked)
    }
}

/// Until when what was said in a chat was deleted here, for those that this person was asked back to.
async fn all_before(client: &Client) -> Result<BTreeMap<OwnedRoomId, u64>> {
    let saved = client.state_store().get_custom_value(BEFORE_KEY).await?;
    let mut before: BTreeMap<_, _> = saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default();
    let now = crate::clock::surely_now();
    before.retain(|_, at: &mut u64| now < at.saturating_add(REMEMBERED));
    Ok(before)
}

/// The keys of what was said until then are gone. The server hands those messages out again when
/// the person is asked back, and nobody has to look at a row of messages that they threw away.
pub(crate) async fn deleted_until(room: &Room) -> Option<u64> {
    let before = all_before(&room.client()).await.ok()?;
    // The last message is the one that says that the user is out, and the server's clock is known to about
    // a second.
    let until = before.get(room.room_id()).copied();
    until.map(|until| until.saturating_add(2_000))
}

/// Whether something was said in a chat. An invitation has nothing.
pub(crate) async fn has_messages(room: &Room) -> bool {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return true;
    };
    match cache.stored_events(room.room_id()).await {
        Ok(events) => events.iter().any(is_message),
        Err(_) => true,
    }
}

/// Whether this person has ever done anything in a chat, so they were in it.
pub(crate) async fn has_own(room: &Room) -> bool {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return true;
    };
    let own = room.own_user_id();
    match cache.stored_events(room.room_id()).await {
        Ok(events) => events
            .iter()
            .any(|one| one.sender().as_deref() == Some(own)),
        Err(_) => true,
    }
}

/// By the server's word.
fn came_at(event: &TimelineEvent) -> Option<u64> {
    Some(sane(event.timestamp()?.get().into()))
}

/// When a message was written stands inside the encryption. The server could give one from before the chat was
/// deleted a later time, and it would stay. Or new ones an earlier time, and they would go.
pub(crate) fn written_at(event: &TimelineEvent) -> Option<u64> {
    let is_opened = event.encryption_info().is_some();
    let written = is_opened.then(|| written_in(event.raw())).flatten();
    written.or_else(|| came_at(event))
}

/// The same for one that is known to be opened. Nobody can have written it tomorrow.
fn written_in<T>(event: &Raw<T>) -> Option<u64> {
    let written = event.get_field::<u64>(WRITTEN).ok().flatten();
    written.filter(|written| *written <= words_until() + CLOCKS_DIFFER)
}

/// Whether a message that is opened is from before the chat was deleted, see [`deleted_until`]. A key of it can
/// still come from somewhere, and then the chat, the search and the list of chats don't show it all the same.
pub(crate) fn is_from_before<T>(until: Option<u64>, event: &Raw<T>, came: Option<u64>) -> bool {
    let at = written_in(event).or(came.map(sane));
    until.is_some_and(|until| at.is_some_and(|at| at <= until))
}

pub(crate) fn is_message(event: &TimelineEvent) -> bool {
    let state = event.raw().get_field::<Value>("state_key");
    state.ok().flatten().is_none()
}

/// The chats that this person deleted since then, and when.
pub(crate) async fn since(client: &Client, since: u64) -> Result<BTreeMap<OwnedRoomId, u64>> {
    let mut gone = all_before(client).await?;
    let known = for_sure(client).await?.into_iter();
    // Whoever knows of those says it itself. And one that this device hasn't left yet is still in use: another device would
    // empty it for good.
    let counts = |one: &Gone| !one.never_here && !one.had_nothing && one.next != NOT_YET;
    for (id, one) in known.filter(|(_, one)| counts(one)) {
        let at = gone.entry(id).or_default();
        *at = (*at).max(one.at);
    }
    gone.retain(|_, at| *at >= since);
    Ok(gone)
}

/// The invitations that are over since then, see [`Gone::had_nothing`].
pub(crate) async fn declined_since(
    client: &Client,
    since: u64,
) -> Result<BTreeMap<OwnedRoomId, u64>> {
    let gone = for_sure(client).await?.into_iter();
    let gone =
        gone.filter(|(_, one)| one.had_nothing && !one.never_here && !one.back && one.at >= since);
    let gone = gone.filter(|(_, one)| one.next != NOT_YET);
    Ok(gone.map(|(id, one)| (id, one.at)).collect())
}

impl Active {
    /// Those that this person deleted lately, here or on another device.
    pub(crate) async fn deleted_chats(&self) -> BTreeSet<OwnedRoomId> {
        all(&self.client).await.into_keys().collect()
    }

    /// The same without the invitations.
    pub(crate) async fn chats_whose_keys_go(&self) -> BTreeSet<OwnedRoomId> {
        let gone = all(&self.client).await.into_iter();
        let gone = gone.filter(|(_, one)| !one.had_nothing);
        gone.map(|(id, _)| id).collect()
    }

    async fn change_gone(&self, change: impl FnOnce(&mut All)) -> Result<()> {
        let _turn = self.gone.0.lock().await;
        let mut gone = for_sure(&self.client).await?;
        change(&mut gone);
        let saved = serde_json::to_vec(&gone)?;
        let store = self.client.state_store();
        store
            .set_custom_value(STORE_KEY, saved)
            .await
            .map_err(|error| {
                tracing::error!("What was deleted couldn't be saved: {error}");
                crate::error::of_a_full_disk(&error)
                    .unwrap_or_else(|| Error::new("internal", "That couldn’t be saved."))
            })?;
        Ok(())
    }

    /// The person is in this chat again, so an older word about it doesn't count any more.
    pub(crate) async fn is_back(&self, room: &Room) -> Result<()> {
        if let Some(mut gone) = all(&self.client).await.remove(room.room_id()) {
            // It was deleted on another device, and this one hears of it only now. What was said
            // until then goes here too, although the chat goes on.
            if gone.is_news()
                && !gone.had_nothing
                && let Err(error) = self.forget_until(room, gone.at).await
            {
                // It's looked at again, as long as the word is there.
                tracing::warn!("What was deleted elsewhere is still here: {error}");
                return Ok(());
            }
            // Nor does what waited here since before that go out into the chat that began anew.
            if gone.is_news() && !gone.had_nothing {
                self.lose_what_waited(room, gone.at).await;
            }
            // The keys from before went from here, and they're still in the backup.
            if !gone.unlocked && !gone.keys.is_empty() {
                self.change_keys_left(|left| {
                    let left = left.entry(room.room_id().to_owned());
                    left.or_default().extend(std::mem::take(&mut gone.keys));
                })
                .await?;
            }
            self.change_gone(|all| {
                // Another word can have come while all that went.
                let is_it = |now: &Gone| (now.at, now.since) == (gone.at, gone.since);
                let Some(now) = all.get_mut(room.room_id()).filter(|now| is_it(now)) else {
                    return;
                };
                // What was said before that still has to go from the other devices. Not if this person never left it.
                if now.tell.is_some() && !now.had_nothing && now.next != NOT_YET {
                    now.back = true;
                    now.next = 0;
                } else {
                    all.remove(room.room_id());
                }
            })
            .await?;
        }
        Ok(())
    }

    async fn keys_left(&self) -> Result<BTreeMap<OwnedRoomId, BTreeSet<String>>> {
        let left = self
            .client
            .state_store()
            .get_custom_value(KEYS_LEFT)
            .await?;
        let left = left.and_then(|left| serde_json::from_slice(&left).ok());
        Ok(left.unwrap_or_default())
    }

    async fn change_keys_left(
        &self,
        change: impl FnOnce(&mut BTreeMap<OwnedRoomId, BTreeSet<String>>),
    ) -> Result<()> {
        static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _turn = TURN.lock().await;
        let mut left = self.keys_left().await?;
        change(&mut left);
        let store = self.client.state_store();
        if left.is_empty() {
            store.remove_custom_value(KEYS_LEFT).await?;
        } else {
            let left = serde_json::to_vec(&left)?;
            store.set_custom_value(KEYS_LEFT, left).await?;
        }
        Ok(())
    }

    /// Of chats that this person deleted and is in again. Only these keys: others may be from after that.
    async fn forget_keys_left(&self) -> Result<()> {
        static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _turn = TURN.lock().await;
        let backup = self.client.encryption().symmetric_backup();
        for (room, keys) in self.keys_left().await? {
            for key in &keys {
                // None may be on its way up.
                let _turn = self.backup.lock().await;
                backup.forget_session(&room, key).await?;
            }
            self.change_keys_left(|left| {
                if let Some(now) = left.get_mut(&room) {
                    now.retain(|key| !keys.contains(key));
                    if now.is_empty() {
                        left.remove(&room);
                    }
                }
            })
            .await?;
        }
        Ok(())
    }

    /// This person leaves a chat. In a group the others hear it first, and then the server. If the app is closed in
    /// between, it goes on from here.
    pub(crate) async fn will_go(&self, room: &Room, announced: bool) -> Result<()> {
        let (id, word) = (room.room_id().to_owned(), self.word(room, announced).await);
        self.change_gone(|gone| drop(gone.insert(id, word))).await
    }

    /// The person reads that the server didn't let them go, and may write there again.
    pub(crate) async fn didnt_go(&self, room: &Room) -> Result<()> {
        self.change_gone(|gone| {
            if let Some(one) = gone.get_mut(room.room_id())
                && one.next == NOT_YET
            {
                one.goes_on = false;
            }
        })
        .await
    }

    /// The app ended before the server had answered, and the chat is in the list as usual. Whoever writes there again
    /// wants it, and what they write doesn't go with it.
    pub(crate) async fn writes_there(&self, room: &Room) -> Result<()> {
        let gone = all(&self.client).await.remove(room.room_id());
        let Some(gone) = gone.filter(|one| one.next == NOT_YET) else {
            return Ok(());
        };
        if !gone.announced {
            return self.is_back(room).await;
        }
        // The others may have read that this person leaves, and give them no keys any more.
        if gone.goes_on {
            return Err(Error::new(
                "leaves_later",
                "You’re leaving this group. That’s done as soon as there’s a connection.",
            ));
        }
        Ok(())
    }

    async fn word(&self, room: &Room, announced: bool) -> Gone {
        Gone {
            // By the server's clock, like the times of the messages. What this device has read counts in any case.
            // But nothing that came is from later than now, whatever it says.
            at: to_sign().max(
                self.newest(room, written_at)
                    .await
                    .min(words_until() + CLOCKS_DIFFER),
            ),
            since: crate::clock::to_sign(),
            heard: None,
            tell: Some(TRIES),
            told: 0,
            // Nobody is told before it has worked here.
            next: NOT_YET,
            done: None,
            unlocked: false,
            emptied: false,
            keys: Vec::new(),
            announced,
            by: None,
            never_here: false,
            had_nothing: room.state() == RoomState::Invited,
            back: false,
            goes_on: true,
        }
    }

    /// An invitation goes that nobody has to answer any more, or a chat of which this device has nothing. The user
    /// didn't ask for it. Or the user declines. Returns whether that changed anything.
    pub(crate) async fn drop_empty(&self, room: &Room) -> Result<bool> {
        // The user deleted the chat before they were asked back, and not all of that is done. So that word stands.
        let before = all(&self.client).await.remove(room.room_id());
        let is_open = |one: Gone| !one.had_nothing && (one.tell.is_some() || !one.unlocked);
        if before.is_some_and(is_open) && room.state() == RoomState::Invited {
            room.leave().await?;
            return Ok(true);
        }
        if has_messages(room).await {
            // Somebody who was taken out kept the chat to read, and was asked back. It stays as it was before that.
            if room.state() != RoomState::Invited || rooms::accepted_elsewhere(room).await? {
                return Ok(false);
            }
            room.leave().await?;
            return Ok(true);
        }
        let mut word = self.word(room, false).await;
        word.had_nothing = true;
        self.delete_by(room, word).await?;
        Ok(true)
    }

    /// Another device took a chat for an invitation that is over, and here it isn't one.
    async fn is_more_than_that(&self, room: &Room, one: &Gone) -> Result<bool> {
        Ok(one.had_nothing
            && (has_messages(room).await
                || one.tell.is_none() && crate::let_in::knows_people(room).await?))
    }

    /// Delete a chat here, with everything that belongs to it, and let the other devices know.
    pub(crate) async fn delete_chat(&self, room: &Room, announced: bool) -> Result<()> {
        // The server can make an invitation out of a chat. Whoever turns that down doesn't mean what
        // was said before.
        if room.state() == RoomState::Invited && has_messages(room).await {
            room.leave().await?;
            return Ok(());
        }
        self.delete_by(room, self.word(room, announced).await).await
    }

    /// A chat that was left halfway, unless somebody has let this person in again since. Returns whether the list of chats
    /// changed.
    pub(crate) async fn go_on_leaving(&self, room: &Room) -> Result<bool> {
        let Some(before) = all(&self.client).await.remove(room.room_id()) else {
            return Ok(false);
        };
        // Whoever asked may have looked before the person read that it didn't work.
        if !before.goes_on && !before.announced && !rooms::is_with_blocked(room).await {
            self.is_back(room).await?;
            return Ok(false);
        }
        // Said again with each try, and somebody can have let them in between two.
        let since = if before.since == 0 {
            before.at
        } else {
            before.since
        };
        // They left on another device too, and were asked back there. The server alone can't say so: somebody who only
        // has a new name looks like that as well.
        if crate::let_in::was_let_in_since(room, since).await? {
            self.is_back(room).await?;
            return Ok(false);
        }
        // Somebody was blocked on a device without a connection, and written with on another one for days after that.
        if !before.announced && self.wrote_there_after(room, since).await {
            self.is_back(room).await?;
            return Ok(false);
        }
        let heir = rooms::hand_over_later(room).await;
        rooms::step_back_later(room, heir).await;
        let mut word = self.word(room, before.announced).await;
        word.since = since;
        word.had_nothing = before.had_nothing;
        // What the others wrote since the press stays on this person's other devices, however often it's tried.
        if before.at > 0 {
            word.at = before.at;
        }
        // All that took a while, and somebody can have written there again in the meantime.
        let now = all(&self.client).await.remove(room.room_id());
        if now.is_none_or(|now| now.since != before.since) {
            return Ok(false);
        }
        self.delete_by(room, word).await?;
        Ok(true)
    }

    async fn delete_by(&self, room: &Room, word: Gone) -> Result<()> {
        // Before and after, because the app can be closed in between, and until it's left the server
        // still lists it.
        for left in [false, true] {
            let (id, mut word) = (room.room_id().to_owned(), word.clone());
            if left {
                word.next = 0;
            }
            self.change_gone(|gone| drop(gone.insert(id, word))).await?;
            if !left && room.state() != RoomState::Left {
                room.leave().await?;
            }
        }
        self.forget_its_place(room).await?;
        self.clear(room, true).await?;
        self.gone_now(room).await
    }

    async fn forget_its_place(&self, room: &Room) -> Result<()> {
        // If it was muted, the account would go on saying that there was such a chat.
        let settings = self.client.notification_settings().await;
        let unmuted = settings
            .delete_user_defined_room_rules(room.room_id())
            .await;
        if let Err(error) = unmuted {
            tracing::info!("The account still has the rule of a deleted chat: {error}");
        }
        for what in [What::Muted, What::Archived] {
            aside::set(self, room.room_id(), what, false).await?;
        }
        // And whoever is asked back later would find it in the archive, or at the top.
        let tags = room.tags().await.ok().flatten().unwrap_or_default();
        for tag in [rooms::archived(), TagName::Favorite] {
            if tags.contains_key(&tag)
                && let Err(error) = room.remove_tag(tag).await
            {
                tracing::info!("The account still has the place of a deleted chat: {error}");
            }
        }
        Ok(())
    }

    /// Whether there are messages from after that time, going by what this device has. Clocks differ
    /// a little, and what was on its way may still have come.
    async fn goes_on_after(&self, room: &Room, at: u64) -> bool {
        const A_LITTLE: u64 = 10 * 60 * 1000;
        // The server can give an old message a new time, and whoever wrote one can say that it's from tomorrow.
        // Then the chat would stay on this device.
        // This person's own words count by themselves: the server could give all that came since an old time as well,
        // and the chat would go with everything that they have written in it.
        let own = room.own_user_id();
        let sure = |event: &TimelineEvent| {
            let written = written_at(event)?;
            if event.sender().as_deref() == Some(own) {
                return Some(written);
            }
            Some(came_at(event)?.min(written))
        };
        self.newest(room, sure).await > at.saturating_add(A_LITTLE)
    }

    /// Whether this person has written there after that time. What the others wrote doesn't count.
    async fn wrote_there_after(&self, room: &Room, at: u64) -> bool {
        const A_LITTLE: u64 = 10 * 60 * 1000;
        let own = room.own_user_id();
        let mine = |event: &TimelineEvent| {
            written_at(event).filter(|_| event.sender().as_deref() == Some(own))
        };
        self.newest(room, mine).await > at.saturating_add(A_LITTLE)
    }

    /// When the newest message that this device could read was sent.
    async fn newest(&self, room: &Room, sent: impl Fn(&TimelineEvent) -> Option<u64>) -> u64 {
        let Some(cache) = self.client.event_cache() else {
            return 0;
        };
        let events = cache.stored_events(room.room_id()).await;
        let events = events.unwrap_or_default().into_iter();
        let events = events.filter(|event| event.encryption_info().is_some());
        events.filter_map(|event| sent(&event)).max().unwrap_or(0)
    }

    async fn gone_now(&self, room: &Room) -> Result<()> {
        let id = room.room_id();
        let mut until = None;
        self.change_gone(|gone| {
            if let Some(one) = gone.get_mut(id) {
                one.done = Some(crate::clock::written_down());
                if one.next == NOT_YET {
                    one.next = 0;
                }
                until = Some(one.at).filter(|_| !one.had_nothing);
            }
        })
        .await?;
        if let Some(until) = until {
            self.remember_until(room, until).await?;
        }
        Ok(())
    }

    /// Everything that was said in a chat until then goes from this device, with its files, its
    /// words in the search and its keys. What came later stays.
    ///
    /// The keys go from the backup in `forget_keys_left`. Their names are written down first: once they're gone here,
    /// nothing else knows them.
    async fn forget_until(&self, room: &Room, at: u64) -> Result<()> {
        let Some(cache) = self.client.event_cache() else {
            return Ok(());
        };
        let id = room.room_id();
        let is_old = |event: &TimelineEvent| written_at(event).is_some_and(|sent| sent <= at);
        // They only open what goes now.
        let encryption = self.client.encryption();
        let mut keys = Vec::new();
        for key in encryption.room_keys_here(id).await? {
            let events = cache.stored_events_of_session(id, &key).await;
            let events = events.map_err(internal)?;
            if !events.is_empty() && events.iter().all(is_old) {
                keys.push(key);
            }
        }
        // First, because an open chat hides what goes by that.
        self.remember_until(room, at).await?;
        if !keys.is_empty() {
            self.change_keys_left(|left| {
                let left = left.entry(id.to_owned()).or_default();
                left.extend(keys.iter().cloned());
            })
            .await?;
        }
        // Before the messages, because the server may just be handing them out once more.
        for key in &keys {
            encryption.forget_room_key(id, key).await?;
        }
        for wait in [0, 1_000] {
            // One of them can have been opened just before, and it's stored a moment later.
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let mut old = cache.stored_events(id).await.map_err(internal)?;
            old.retain(|event| is_message(event) && is_old(event) && !is_deleted(event.raw()));
            for event in &old {
                self.forget_all_of(room, event).await;
            }
            let old: Vec<OwnedEventId> = old
                .iter()
                .filter_map(|event| event.event_id().map(ToOwned::to_owned))
                .collect();
            self.empty_copies(room, &old).await?;
        }
        for key in keys {
            // It can have come back from the backup meanwhile.
            encryption.forget_room_key(id, &key).await?;
        }
        Ok(())
    }

    /// The server hands those messages out again. See `deleted_until`.
    async fn remember_until(&self, room: &Room, until: u64) -> Result<()> {
        let id = room.room_id();
        let _turn = self.gone.0.lock().await;
        // Without it the chat is gone all the same.
        let Ok(mut before) = all_before(&self.client).await else {
            return Ok(());
        };
        let at = before.entry(id.to_owned()).or_default();
        *at = until.max(*at);
        let saved = serde_json::to_vec(&before)?;
        let store = self.client.state_store();
        if let Err(error) = store.set_custom_value(BEFORE_KEY, saved).await {
            tracing::warn!("When a chat was deleted couldn't be saved: {error}");
        }
        Ok(())
    }

    /// Files, words that can be searched, and everything else that this device has of a chat.
    ///
    /// Only the device where it was deleted asks the server to forget it, once, right after leaving. If
    /// someone asks this person back while the server does that, it forgets the invitation as well,
    /// for good, and no device ever hears of it.
    async fn clear(&self, room: &Room, first: bool) -> Result<()> {
        // What people signed about it goes below.
        let name = rooms::name(room).await;
        // First what nobody comes back to once the chat is gone: the app can end right after that.
        let until = all(&self.client)
            .await
            .get(room.room_id())
            .filter(|one| !one.had_nothing)
            .map(|one| one.at);
        if let Some(until) = until {
            self.remember_until(room, until).await?;
            // They go from here with the chat, and until they're gone from the backup somebody has to know them.
            let keys = self.client.encryption();
            let keys = keys.every_room_key_here(room.room_id()).await?;
            self.change_gone(|gone| {
                if let Some(one) = gone.get_mut(room.room_id()).filter(|one| !one.unlocked) {
                    one.keys.extend(keys);
                    one.keys.sort_unstable();
                    one.keys.dedup();
                }
            })
            .await?;
        }
        {
            let _turn = self.drafts.lock().await;
            // On a full disk the files have to go first. It's tried once more below.
            if let Err(error) = room.clear_composer_draft(None).await {
                tracing::info!("The draft of a deleted chat goes later: {error}");
            }
        }
        self.timelines.lock().await.remove(room.room_id().as_str());
        crate::let_in::forget(room).await;
        crate::timer::forget(room).await;
        rooms::wants_nothing_more(room).await;
        crate::spent::forget(&self.client, room.room_id()).await;
        if let Some(cache) = self.client.event_cache() {
            match cache.stored_events(room.room_id()).await {
                Ok(events) => {
                    for event in events {
                        self.forget_all_of(room, &event).await;
                    }
                }
                // Better the chat without its files than not at all.
                Err(error) => tracing::warn!("The files of a chat stay: {error}"),
            }
        }
        self.forget_what_waits_in(room, None, (!first).then_some(name))
            .await;
        self.forget_endings_in(room.room_id()).await;
        // The server may have forgotten it already, or someone asked this person back just now.
        if !first || room.state() == RoomState::Joined || room.forget().await.is_err() {
            room.forget_here().await?;
        }
        // And last, because the text box is still there when the chat goes. Otherwise the words would
        // stand there again if someone asks this person back.
        let _turn = self.drafts.lock().await;
        room.clear_composer_draft(None).await?;
        Ok(())
    }

    /// What was never sent lies here with its files, and nothing else knows of those. All of it, or what was written
    /// until then. The user hears of it with this name of the chat, if it was another device that deleted it.
    async fn forget_what_waits_in(&self, room: &Room, until: Option<u64>, tell: Option<String>) {
        let Ok((echoes, _)) = room.send_queue().subscribe().await else {
            return;
        };
        if echoes.is_empty() {
            return;
        }
        let mut messages = 0;
        // First the word of it: the app can end after any of them, and then nobody would know that they ever waited.
        let counted = echoes.iter().filter(|echo| match &echo.content {
            LocalEchoContent::Event {
                serialized_event,
                send_handle,
                ..
            } => {
                let written = crate::clock::at_the_server(send_handle.created_at.get().into());
                until.is_none_or(|until| written <= until)
                    && is_message_of_its_own(serialized_event)
            }
            _ => false,
        });
        let word = tell.map(|name| Lost {
            name,
            waited: counted.count(),
        });
        let word = word.filter(|word| word.waited > 0);
        if let Some(word) = &word
            && let Err(error) = self.change_lost(|lost| lost.push(word.clone())).await
        {
            tracing::warn!("Nobody hears that something wasn't sent: {error}");
        }
        for echo in echoes {
            let LocalEchoContent::Event {
                serialized_event,
                send_handle,
                ..
            } = echo.content
            else {
                continue;
            };
            let written = crate::clock::at_the_server(send_handle.created_at.get().into());
            if until.is_some_and(|until| written > until) {
                continue;
            }
            let is_message = is_message_of_its_own(&serialized_event);
            let (content, _) = serialized_event.raw();
            let content = content.deserialize_as_unchecked::<RoomMessageEventContent>();
            match send_handle.abort().await {
                Ok(is_gone) => messages += usize::from(is_gone && is_message),
                Err(error) => tracing::warn!("Something that waited in a chat stays: {error}"),
            }
            if let Ok(content) = content {
                self.forget_cancelled_files(&content.msgtype).await;
            }
        }
        tracing::info!("{messages} messages that waited went with a chat");
        // Some of them had gone out already.
        if let Some(word) = word.filter(|word| word.waited != messages) {
            let corrected = self.change_lost(|lost| {
                if let Some(at) = lost.iter().rposition(|one| *one == word) {
                    lost[at].waited = messages;
                }
                lost.retain(|one| one.waited > 0);
            });
            if let Err(error) = corrected.await {
                tracing::warn!("How much wasn't sent is said wrongly: {error}");
            }
        }
    }

    async fn change_lost(&self, change: impl FnOnce(&mut Vec<Lost>)) -> Result<()> {
        static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _turn = TURN.lock().await;
        let store = self.client.state_store();
        let saved = store.get_custom_value(LOST).await?;
        let mut lost: Vec<Lost> = saved
            .and_then(|saved| serde_json::from_slice(&saved).ok())
            .unwrap_or_default();
        change(&mut lost);
        if lost.is_empty() {
            store.remove_custom_value(LOST).await?;
        } else {
            store
                .set_custom_value(LOST, serde_json::to_vec(&lost)?)
                .await?;
        }
        Ok(())
    }

    /// The chat was deleted on another device then, and goes on. What was written here before that, and never sent,
    /// belongs to the chat that was deleted.
    pub(crate) async fn lose_what_waited(&self, room: &Room, until: u64) {
        let name = rooms::name(room).await;
        self.forget_what_waits_in(room, Some(until), Some(name))
            .await;
    }

    /// Tell this person's other devices what was deleted, unless they know.
    pub(crate) async fn tell_what_is_gone(&self) -> Result<()> {
        let gone = for_sure(&self.client).await?;
        for (room, one) in gone {
            let Some(tries) = one.tell.filter(|_| crate::clock::surely_now() >= one.next) else {
                continue;
            };
            let word = Word {
                room: room.clone(),
                at: one.at,
                had_nothing: one.had_nothing,
            };
            let devices = trust::devices_to_tell(&self.client).await?;
            let mut left = None;
            let mut pause = None;
            let mut all_know = false;
            if !devices.is_empty() {
                let failed =
                    crate::own::send_as(&self.client, devices.iter().collect(), EVENT, &word)
                        .await?;
                if failed.is_empty() {
                    all_know = true;
                    pause = REPEAT.get(usize::from(one.told)).copied();
                    left = pause.map(|_| tries);
                } else {
                    tracing::info!("{} devices can't be told that a chat is gone", failed.len());
                    // The first one counts down, so that the next look doesn't come right after this one.
                    let since = crate::clock::surely_now().saturating_sub(one.at);
                    left = (since < TRIED).then_some(tries.saturating_sub(1).max(1));
                    let often = u32::from(TRIES.saturating_sub(tries));
                    pause = Some((60 * 1000) << often.min(8));
                }
            }
            self.change_gone(|gone| {
                // It can have been deleted once more meanwhile.
                let is_it = |now: &&mut Gone| (now.at, now.since) == (one.at, one.since);
                if let Some(one) = gone.get_mut(&room).filter(is_it) {
                    one.tell = left;
                    if let Some(pause) = pause {
                        one.told += u8::from(all_know);
                        one.next = crate::clock::surely_now() + pause;
                    }
                }
            })
            .await?;
        }
        Ok(())
    }

    /// Another device of this person says that a chat was deleted there.
    async fn hear_what_is_gone(&self, message: ToDeviceMessage) -> Result<()> {
        let Some(by) = trust::own_device_of(&self.client, &message).await else {
            return Err(Error::bad_request("It isn’t from an approved device."));
        };
        let Word {
            room,
            at,
            had_nothing,
        } = message
            .raw
            .get_field("content")?
            .ok_or_else(|| Error::bad_request("It’s empty."))?;
        let by = crate::devices::mark(&by);
        if had_nothing {
            return self.note_what_is_declined(&by, [(room, at)]).await;
        }
        self.note_gone(&by, [(room, at)], false).await
    }

    pub(crate) async fn note_what_is_declined(
        &self,
        by: &str,
        all: impl IntoIterator<Item = (OwnedRoomId, u64)>,
    ) -> Result<()> {
        let mut over = Vec::new();
        for (room, at) in all {
            if let Some(here) = self.client.get_room(&room) {
                // The server showed it there as an invitation, or as empty. Here it isn't.
                if has_messages(&here).await || crate::let_in::knows_people(&here).await? {
                    tracing::warn!("Another device took a chat for an invitation that is over");
                    continue;
                }
            }
            over.push((room, at));
        }
        self.note_gone(by, over, true).await
    }

    /// To be called with what another device of this person said, and `look_for_deleted` after it.
    pub(crate) async fn note_what_is_gone(
        &self,
        by: &str,
        all: impl IntoIterator<Item = (OwnedRoomId, u64)>,
    ) -> Result<()> {
        self.note_gone(by, all, false).await
    }

    async fn note_gone(
        &self,
        by: &str,
        all: impl IntoIterator<Item = (OwnedRoomId, u64)>,
        had_nothing: bool,
    ) -> Result<()> {
        let here = self.client.rooms().into_iter();
        let here: BTreeSet<_> = here.map(|room| room.room_id().to_owned()).collect();
        self.change_gone(|gone| {
            let of_this = gone.values().filter(|one| one.by.as_deref() == Some(by));
            let mut left = MOST_GONE.saturating_sub(of_this.count());
            for (room, at) in all {
                // An invitation that is over says nothing about a chat that was deleted after that.
                let is_known = |one: &Gone| had_nothing || !one.had_nothing;
                let at = at.min(words_until());
                if let Some(known) = gone.get_mut(&room).filter(|one| is_known(one)) {
                    // Deleted, begun again, and deleted once more: the last time counts, whichever comes first.
                    if !had_nothing && !known.had_nothing && at > known.at {
                        known.at = at;
                        (known.done, known.emptied) = (None, false);
                        // Whoever deleted it now tells the others, and leaves it at the server.
                        (known.unlocked, known.tell) = (false, None);
                        (known.told, known.next) = (0, 0);
                        known.heard = Some(crate::clock::written_down());
                        known.by = Some(by.to_owned());
                        known.back = false;
                    }
                    continue;
                }
                // More than anybody deletes. But one that makes them up doesn't keep out what the others say, and
                // what is here to be deleted goes in any case.
                if left == 0 && !here.contains(&room) {
                    continue;
                }
                left = left.saturating_sub(1);
                let word = Gone {
                    // A clock that is ahead doesn't reach into the future.
                    at,
                    since: 0,
                    heard: Some(crate::clock::written_down()),
                    tell: None,
                    told: 0,
                    next: 0,
                    done: None,
                    unlocked: false,
                    emptied: false,
                    keys: Vec::new(),
                    announced: false,
                    by: Some(by.to_owned()),
                    never_here: false,
                    had_nothing,
                    back: false,
                    goes_on: false,
                };
                gone.insert(room, word);
            }
        })
        .await
    }

    /// Take the chats away that this person deleted. Says whether the list of chats changed. In `lost`
    /// is what waited here to be sent, and goes with a chat that another device deleted.
    async fn drop_deleted(&self) -> Result<bool> {
        let client = &self.client;
        // Looked up first, so that nothing that happens meanwhile is judged by an older answer.
        let mut gone = all(client).await;
        let here: Vec<_> = client
            .rooms()
            .into_iter()
            .map(|room| (room.state(), room))
            .collect();
        let there = client.send(joined_rooms::v3::Request::new()).await?;
        let mut changed = false;
        let mut invited = Vec::new();
        for (state, room) in &here {
            if *state == RoomState::Invited && rooms::is_direct(room).await {
                invited.push(room.room_id().to_owned());
            }
        }
        let to_ask_about = rooms::to_ask_about(&invited);
        for (before, room) in here {
            if room.state() != before {
                continue;
            }
            let id = room.room_id();
            if self.leaving.lock().unwrap().contains(id) {
                continue;
            }
            // The person was blocked without a connection, and the server heard it later. Or the two
            // have another chat, and nobody is in this one any more.
            let joined = there.joined_rooms.iter().any(|one| one == id);
            let is_from_blocked = rooms::is_from_blocked(&room).await;
            if is_from_blocked && joined {
                // They've accepted it on another device long since, and this one still shows the invitation.
                room.joined_elsewhere().await?;
                changed = true;
                continue;
            }
            if is_from_blocked || to_ask_about.contains(id) && rooms::is_left_over(&room).await {
                match self.drop_empty(&room).await {
                    Ok(went) => changed |= went,
                    Err(error) => tracing::info!("An invitation stays for now: {error}"),
                }
                continue;
            }
            // Its messages can have come only after that word.
            if let Some(one) = gone.get(id)
                && self.is_more_than_that(&room, one).await?
            {
                self.is_back(&room).await?;
                gone.remove(id);
            }
            match (before, gone.contains_key(id)) {
                // It was left, and the server never heard of it, but the others did. Or it's the chat with
                // someone who was blocked without a connection. Or the app was closed before anything came of it.
                (RoomState::Joined, true)
                    if joined
                        && gone[id].next == NOT_YET
                        && (gone[id].announced
                            || gone[id].goes_on
                            || rooms::is_with_blocked(&room).await) =>
                {
                    match self.go_on_leaving(&room).await {
                        Ok(went) => changed |= went,
                        Err(error) => tracing::info!("A chat is left later: {error}"),
                    }
                }
                // Joined again since then.
                (_, true) if joined => {
                    self.is_back(&room).await?;
                    changed |= gone[id].is_news();
                }
                // Something was said there since. The word is about an earlier time.
                (_, true) if self.goes_on_after(&room, gone[id].at).await => {
                    self.is_back(&room).await?;
                    changed |= gone[id].is_news();
                }
                // Another device said no to it. A device that was away for long isn't told by the
                // server. It forgets only what this person isn't asked to any more.
                (RoomState::Invited, true) if gone[id].is_news() => {
                    let ask = forget_room::v3::Request::new(id.to_owned());
                    match client.send(ask).await {
                        Ok(_) => {
                            room.forget_here().await?;
                            self.gone_now(&room).await?;
                        }
                        // They're asked to it, again or still.
                        Err(error)
                            if error
                                .as_client_api_error()
                                .is_some_and(|error| error.status_code.as_u16() == 400) =>
                        {
                            self.is_back(&room).await?;
                        }
                        Err(error) => {
                            tracing::info!("An old invitation stays for now: {error}");
                            continue;
                        }
                    }
                    changed = true;
                }
                (RoomState::Joined | RoomState::Left | RoomState::Banned, true) => {
                    // Deleted here, and the app was closed before the server heard it.
                    let first = gone[id].tell.is_some() && gone[id].done.is_none();
                    // The answer got lost when it was left, or the app was closed then.
                    if first && let Err(error) = self.forget_its_place(&room).await {
                        tracing::info!("A deleted chat can still count as muted: {error}");
                    }
                    // One that can't be cleared now doesn't keep the others here.
                    match self.clear(&room, first).await {
                        Ok(()) => self.gone_now(&room).await?,
                        Err(error) => tracing::warn!("Couldn't clear a deleted chat: {error}"),
                    }
                    changed = true;
                }
                // Only the server says that this person isn't in it any more. It stays to be read.
                (RoomState::Joined, false) if !joined && rooms::is_shut_out(&room).await => {
                    match room.left_elsewhere().await {
                        Ok(()) => changed = true,
                        Err(error) => tracing::warn!("It isn't noted that a chat is over: {error}"),
                    }
                }
                // The server had it wrong before, or it was joined again elsewhere.
                (RoomState::Left | RoomState::Banned, false) if joined => {
                    room.joined_elsewhere().await?;
                    changed = true;
                }
                // An invitation that was answered with no elsewhere. There's nothing in it.
                (RoomState::Left, false)
                    if rooms::was_only_an_invitation(&room).await && !has_messages(&room).await =>
                {
                    match room.forget().await {
                        Ok(()) => changed = true,
                        Err(error) => tracing::info!("An old invitation stays: {error}"),
                    }
                }
                _ => (),
            }
        }
        let (mut never_here, mut few) = (BTreeSet::new(), 5);
        for (id, one) in all(client).await {
            let back = client.get_room(&id).is_some() || there.joined_rooms.contains(&id);
            // This device has put no keys of it into the backup. It can be one of thousands that another device has
            // made up, and each one costs the server a question. So only a few are looked up at a time.
            if !back
                && one.is_news()
                && !one.emptied
                && client.encryption().room_keys_here(&id).await?.is_empty()
            {
                rooms::forget_contact(client, &id).await?;
                never_here.insert(id);
                continue;
            }
            // The device that deleted it may have been lost before it did that.
            if one.never_here && !one.unlocked {
                if few == 0 {
                    continue;
                }
                few -= 1;
            }
            if !back && let Err(error) = self.forget_keys(&id, &one).await {
                tracing::warn!("Keys of a deleted chat stay for now: {error}");
            }
        }
        if !never_here.is_empty() {
            self.change_gone(|gone| {
                for (_, one) in gone.iter_mut().filter(|(id, _)| never_here.contains(*id)) {
                    (one.emptied, one.never_here) = (true, true);
                }
            })
            .await?;
        }
        // The server can hold a key back for as long as it likes.
        let gone = all(client).await;
        for id in all_before(client).await?.into_keys() {
            let back = client.get_room(&id).is_some() || there.joined_rooms.contains(&id);
            if !back && !gone.contains_key(&id) {
                self.forget_late_keys(&id).await?;
            }
        }
        Ok(changed)
    }

    /// The server had the messages of a chat, sealed, and may have kept them. What opens them goes
    /// with the chat, from here and from the backup.
    async fn forget_keys(&self, room: &OwnedRoomId, one: &Gone) -> Result<()> {
        if one.had_nothing && !(one.emptied && one.unlocked) {
            // Another device can have the chat. So they go from here and from the backup only if this one hasn't
            // heard of it for weeks.
            self.note_unknown([room.to_owned()].into()).await?;
            rooms::forget_contact(&self.client, room).await?;
            return self
                .change_gone(|gone| {
                    if let Some(one) = gone.get_mut(room) {
                        (one.emptied, one.unlocked) = (true, true);
                    }
                })
                .await;
        }
        if one.had_nothing {
            return Ok(());
        }
        if one.emptied {
            // That takes them out of the backup as well.
            self.forget_late_keys(room).await?;
        } else {
            let keys = self.client.encryption().every_room_key_here(room).await?;
            if !one.unlocked && !keys.is_empty() {
                self.change_gone(|gone| {
                    if let Some(one) = gone.get_mut(room) {
                        one.keys.extend(keys);
                        one.keys.sort_unstable();
                        one.keys.dedup();
                    }
                })
                .await?;
            }
            self.client.encryption().forget_room_keys(room).await?;
            rooms::forget_contact(&self.client, room).await?;
        }
        if !one.emptied {
            self.change_gone(|gone| {
                if let Some(one) = gone.get_mut(room) {
                    one.emptied = true;
                }
            })
            .await?;
        }
        if !one.unlocked {
            let _turn = self.backup.lock().await;
            // An upload can hold that for minutes. Whoever was asked back meanwhile has new keys in there, and the
            // old ones go by their names.
            if self.client.get_room(room).is_some() {
                return Ok(());
            }
            let backup = self.client.encryption().symmetric_backup();
            backup.forget_room(room).await?;
            self.change_gone(|gone| {
                if let Some(one) = gone.get_mut(room) {
                    one.unlocked = true;
                    one.keys.clear();
                }
            })
            .await?;
        }
        Ok(())
    }

    /// A key can still come after that, from someone who wrote just before. But if this person was
    /// asked back a moment ago, the keys of the chat can be here before the invitation is, and without
    /// them the first messages would stay closed for good. So these go a little later, if nobody asked.
    async fn forget_late_keys(&self, room: &OwnedRoomId) -> Result<()> {
        let keys = self.client.encryption().room_keys_here(room).await?;
        if keys.is_empty() {
            return Ok(());
        }
        let (client, room) = (self.client.clone(), room.clone());
        self.spawn(async move {
            tokio::time::sleep(ASKED_BACK).await;
            if client.get_room(&room).is_some() {
                return;
            }
            for key in keys {
                // It can be in there already: whatever comes goes to the backup a moment later. That goes
                // first, or nobody would know any more that there's something left to do.
                let backup = client.encryption().symmetric_backup();
                if let Err(error) = backup.forget_session(&room, &key).await {
                    tracing::warn!(
                        "A late key of a deleted chat stays in the backup for now: {error}"
                    );
                    continue;
                }
                if let Err(error) = client.encryption().forget_room_key(&room, &key).await {
                    tracing::warn!("A late key of a deleted chat stays for now: {error}");
                }
            }
        });
        Ok(())
    }
}

impl Engine {
    pub(crate) fn watch_gone(&self, active: &Arc<Active>) {
        let kinds = vec![EVENT.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        let mut messages = Box::pin(messages);
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            while let Some(message) = messages.next().await {
                let Some(active) = weak.upgrade() else { return };
                if let Err(error) = active.hear_what_is_gone(message).await {
                    tracing::warn!("Ignored a word about a deleted chat: {error}");
                    continue;
                }
                engine.look_for_deleted(&active).await;
            }
        });
    }

    /// What was never sent, and went with a chat.
    pub(crate) async fn say_what_was_lost(&self, active: &Active) {
        let mut all = Vec::new();
        if let Err(error) = active.change_lost(|lost| all.append(lost)).await {
            tracing::warn!("It's said once more that something wasn't sent: {error}");
        }
        for one in all {
            self.emit("rooms.not_sent", serde_json::json!(one));
        }
    }

    pub(crate) async fn look_for_deleted(&self, active: &Active) {
        let looked = active.drop_deleted().await;
        self.say_what_was_lost(active).await;
        if let Err(error) = active.forget_keys_left().await {
            tracing::info!("Older keys of a chat stay in the backup for now: {error}");
        }
        match looked {
            Ok(true) => match rooms::room_list(active).await {
                Ok(list) => self.emit("rooms.list", list),
                Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
            },
            Ok(false) => (),
            Err(error) => tracing::debug!("Couldn't look for deleted chats: {error}"),
        }
        let told = tokio::time::timeout(Duration::from_secs(30), active.tell_what_is_gone()).await;
        if let Ok(Err(error)) = told {
            tracing::info!("The other devices don't know yet what was deleted: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::deserialized_responses::{
        AlgorithmInfo, DecryptedRoomEvent, EncryptionInfo, VerificationState,
    };
    use serde_json::json;

    use super::*;

    #[test]
    fn what_was_said_before_the_deletion_counts_by_its_own_time() {
        let until = Some(1_000_000);
        let said = |written: u64| Raw::new(&json!({ WRITTEN: written })).unwrap();
        // The server says that it's new, and that the new one is old.
        assert!(is_from_before(until, &said(999_999), Some(2_000_000)));
        assert!(!is_from_before(until, &said(1_000_001), Some(1)));
        let silent = Raw::new(&json!({})).unwrap();
        assert!(is_from_before(until, &silent, Some(1_000_000)));
        assert!(!is_from_before(until, &silent, Some(1_000_001)));
        assert!(!is_from_before(None, &said(1), Some(1)));
        // Nobody wrote it tomorrow: the server's time counts then.
        assert!(is_from_before(until, &said(u64::MAX), Some(5)));
    }

    #[test]
    fn the_server_doesnt_say_when_something_was_written() {
        let raw = json!({
            "type": "m.room.message", "event_id": "$a", "sender": "@ann:x",
            "origin_server_ts": 9_000, "content": {}, WRITTEN: 1_000,
        });
        let raw = || Raw::new(&raw).unwrap();
        let info = EncryptionInfo {
            sender: "@ann:x".try_into().unwrap(),
            sender_device: None,
            forwarder: None,
            algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
                curve25519_key: "key".to_owned(),
                sender_claimed_keys: Default::default(),
                session_id: None,
            },
            verification_state: VerificationState::Verified,
        };
        let opened = DecryptedRoomEvent {
            event: raw().cast_unchecked(),
            encryption_info: Arc::new(info),
            unsigned_encryption_info: None,
        };
        let opened = TimelineEvent::from_decrypted(opened, None);
        assert_eq!(written_at(&opened), Some(1_000));
        // In the clear anybody could write that beside it.
        let open = TimelineEvent::from_plaintext(raw().cast_unchecked());
        assert_eq!(written_at(&open), Some(9_000));
    }

    /// A device from the drawer hears it from the others long after.
    #[test]
    fn what_was_deleted_long_ago_counts_from_when_this_device_hears_of_it() {
        let day = 24 * 60 * 60 * 1000;
        let now = 1_000 * day;
        let word = |at: u64, heard: Option<u64>| Gone {
            at,
            since: 0,
            heard,
            tell: None,
            told: 0,
            next: 0,
            done: None,
            unlocked: false,
            emptied: false,
            keys: Vec::new(),
            announced: false,
            by: None,
            never_here: false,
            had_nothing: false,
            back: false,
            goes_on: false,
        };
        assert!(word(now - 200 * day, Some(now)).counts(now));
        assert!(!word(now - 200 * day, None).counts(now));
        assert!(!word(now - 200 * day, Some(now - 100 * day)).counts(now));
    }
}

/// Messages that never went, in a chat that this person left on another device.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Lost {
    name: String,
    waited: usize,
}

/// What waits in a chat to be sent, and is from before this person was last away from it.
pub(crate) enum Waits {
    /// It belongs to the chat that they deleted then, as another device of theirs says.
    Until(u64),
    /// Nobody knows yet whether they deleted it.
    WhoKnows,
}

/// When this person came into a chat with something older in it, and when that was first seen here.
static CAME_BACK: std::sync::Mutex<BTreeMap<OwnedRoomId, (u64, std::time::Instant)>> =
    std::sync::Mutex::new(BTreeMap::new());

/// If something still waits in this chat from before another device deleted it: when that was.
///
/// The word of that device can come after the chat itself, over another connection. So if this person came into the chat
/// after that was written, it waits for the news, of which `has_news` says whether all is here, and a little longer.
/// That they left is only the server's word, so nothing goes for that alone.
pub(crate) async fn waits_from_before(room: &Room, has_news: bool) -> Option<Waits> {
    /// What came with the news is looked at within this time.
    const TAKES: Duration = Duration::from_secs(3);
    /// The device on which they left the chat says so within this time, if it's on.
    const SAYS_SO: Duration = Duration::from_secs(60);
    let (waiting, _) = room.send_queue().subscribe().await.ok()?;
    let written = |one: &LocalEcho| match &one.content {
        LocalEchoContent::Event { send_handle, .. } => Some(crate::clock::at_the_server(
            send_handle.created_at.get().into(),
        )),
        _ => None,
    };
    let oldest = waiting.iter().filter_map(written).min()?;
    let all = all(&room.client()).await;
    let gone = all.get(room.room_id());
    // By a clock that is wrong by days everything here would be from before.
    let is_from_then = |gone: &&Gone| oldest <= gone.at && !crate::clock::is_far_off();
    let gone = gone.filter(|gone| gone.is_news() && !gone.had_nothing && is_from_then(gone));
    if let Some(gone) = gone {
        return Some(Waits::Until(gone.at));
    }
    // What failed for good waits only until the user tries again.
    let goes = |one: &&LocalEcho| {
        let content = &one.content;
        matches!(
            content,
            LocalEchoContent::Event {
                send_error: None,
                ..
            }
        )
    };
    let oldest = waiting.iter().filter(goes).filter_map(written).min()?;
    let own = room.own_user_id();
    let here = room.get_member_no_sync(own).await.ok().flatten()?;
    // A new name makes this later as well.
    let came = here.event().timestamp().map(|at| u64::from(at));
    let Some(came) = came.filter(|came| *came > oldest) else {
        CAME_BACK
            .lock()
            .expect("not poisoned")
            .remove(room.room_id());
        return None;
    };
    if !has_news {
        return Some(Waits::WhoKnows);
    }
    let since = {
        let mut back = CAME_BACK.lock().expect("not poisoned");
        match back.get(room.room_id()) {
            Some((at, since)) if *at == came => *since,
            _ => {
                let now = std::time::Instant::now();
                back.insert(room.room_id().to_owned(), (came, now));
                now
            }
        }
    };
    if since.elapsed() > SAYS_SO {
        return None;
    }
    let client = room.client();
    let events = match client.event_cache() {
        Some(cache) => cache.stored_events(room.room_id()).await.ok(),
        None => None,
    };
    let left = events.iter().flatten().filter_map(|one| left_at(one, own));
    let has_left = left.max().is_some_and(|left| oldest <= left);
    (has_left || since.elapsed() < TAKES).then_some(Waits::WhoKnows)
}

/// When this person left the chat themselves, if that is what the event says.
fn left_at(event: &TimelineEvent, own: &matrix_sdk::ruma::UserId) -> Option<u64> {
    let raw = event.raw();
    let is = |field: &str, value: &str| {
        raw.get_field::<String>(field).ok().flatten().as_deref() == Some(value)
    };
    let is_it =
        is("type", "m.room.member") && is("state_key", own.as_str()) && is("sender", own.as_str());
    let content = raw.get_field::<Value>("content").ok().flatten();
    let left = is_it && content.is_some_and(|it| it["membership"] == "leave");
    left.then(|| raw.get_field::<u64>("origin_server_ts").ok().flatten())?
}

fn is_message_of_its_own(event: &matrix_sdk::store::SerializableEventContent) -> bool {
    let (content, kind) = event.raw();
    let content = content.deserialize_as_unchecked::<Value>();
    kind == "m.room.message" && content.is_ok_and(|it| !crate::sent::belongs_to_another(kind, &it))
}

/// The user hasn't heard of these yet.
const LOST: &[u8] = b"nacre.gone.lost";
