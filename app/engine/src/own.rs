//! What a device tells a new one of the same user, and all of them when one is removed.
//!
//! Whoever signs in on another device has only the server there to ask who their contacts are, and who
//! is out of a group. It could show the new device somebody else, or an older state that this user signed
//! once, though the device that they had until then knows better. So that one tells the new one what it
//! knows, encrypted, as soon as the new one is approved.
//!
//! And one that was away for longer than the server keeps messages asks the others. What was said to it
//! meanwhile is gone from the server, also that a chat or a message was deleted.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    pin::pin,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, RoomMemberships, RoomState, ToDeviceMessage,
    encryption::identities::Device,
    event_cache::Deletion,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedRoomId, OwnedUserId, RoomId, UInt, UserId,
        events::AnyToDeviceEventContent, serde::Raw,
    },
};
use matrix_sdk_base::crypto::{CollectStrategy, KnownAs};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::{
    Active, Engine, Result, aside, blocked,
    clock::{Moment, surely_now, written_down},
    devices,
    disappearing::{internal, now},
    let_in,
    lists::{self, Hearsay, List},
    rooms, timer, trust,
};

const KIND: &str = "io.github.orion2809.known";
/// `{ "since": … }`, in milliseconds since 1970.
const ASK: &str = "io.github.orion2809.known_ask";
/// Since when the others are to be asked, until they have answered.
const ASK_SINCE: &[u8] = b"nacre.own.ask_since";
/// This device has just come, and the others may not have told it everything yet.
const NEW: &[u8] = b"nacre.own.new";
const UNHEARD: &[u8] = b"nacre.own.unheard";
/// Which of the other devices have heard who was removed.
const SAID: &[u8] = b"nacre.own.said_who_is_out";
/// What was deleted in chats that this device doesn't have.
const EARLY: &[u8] = b"nacre.own.early_deletions";
/// Who reads what is known of this device being new writes it back before the next one reads it.
static NEW_TURN: Mutex<()> = Mutex::const_new(());
static EARLY_TURN: Mutex<()> = Mutex::const_new(());
const MOST_EARLY: usize = 4000;
const DAY: u64 = 24 * 60 * 60 * 1000;
/// A new device hears what was deleted since then.
const LONG_AGO: u64 = 400 * DAY;
pub(crate) const KEY: &[u8] = b"nacre.own.known";
/// The devices that were told.
const TOLD: &[u8] = b"nacre.own.told";
/// The server takes 64 KB for one message, and encrypted it's a third longer.
const AT_ONCE: usize = 200;
/// Each of these says through which devices it came.
const HEARSAY_AT_ONCE: usize = 10;
/// Each has a signature with it.
const DELETIONS_AT_ONCE: usize = 80;

/// As whom somebody is known: the fingerprint of their identity.
type Who = BTreeMap<OwnedUserId, String>;

/// The same with how a device came to know it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "AsWritten", into = "AsWritten")]
struct AsWhom {
    name: String,
    /// The user decided it, and otherwise the device just saw them first.
    by_user: bool,
    /// In milliseconds since 1970.
    since: u64,
    /// The user compared the pictures with them.
    checked: bool,
    /// Their identities from before of which the user said that it's still them.
    earlier: Vec<String>,
    /// The devices from which the one that says it has it, if it didn't see it itself: their IDs, and when
    /// they said it, by the server's clock. It can turn out later since when one of them was in other hands.
    through: Vec<(String, u64)>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum AsWritten {
    Heard(String, bool, u64, bool, Vec<String>, Vec<(String, u64)>),
    Whole(String, bool, u64, bool, Vec<String>),
    First(String, bool, u64, bool),
    /// Until 31 December 2026.
    Name(String),
}

impl From<AsWritten> for AsWhom {
    fn from(written: AsWritten) -> Self {
        let (name, by_user, since, checked, earlier, through) = match written {
            AsWritten::Heard(name, by_user, since, checked, earlier, through) => {
                (name, by_user, since, checked, earlier, through)
            }
            AsWritten::Whole(name, by_user, since, checked, earlier) => {
                (name, by_user, since, checked, earlier, Vec::new())
            }
            AsWritten::First(name, by_user, since, checked) => {
                (name, by_user, since, checked, Vec::new(), Vec::new())
            }
            AsWritten::Name(name) => (name, false, u64::MAX, false, Vec::new(), Vec::new()),
        };
        Self {
            name,
            by_user,
            since,
            checked,
            earlier,
            through,
        }
    }
}

impl From<AsWhom> for AsWritten {
    fn from(one: AsWhom) -> Self {
        if !one.through.is_empty() {
            let (name, earlier) = (one.name, one.earlier);
            return Self::Heard(
                name,
                one.by_user,
                one.since,
                one.checked,
                earlier,
                one.through,
            );
        }
        if one.earlier.is_empty() {
            return Self::First(one.name, one.by_user, one.since, one.checked);
        }
        Self::Whole(one.name, one.by_user, one.since, one.checked, one.earlier)
    }
}

impl AsWhom {
    /// Whether nobody can have decided it then, see `know_as`. The one that says so can be the one that is about
    /// to be removed, and nothing that the user says after that would count.
    fn is_never(&self, now: u64) -> bool {
        // A hundred years, and a day more, as it is there.
        const TOO_FAR: u64 = (36_525 + 1) * DAY;
        self.by_user && self.since > now.saturating_add(TOO_FAR)
    }

    /// What the user decided counts more than what a device saw first. Of two decisions the later one counts,
    /// and of two first looks the earlier one: the server can show a new device somebody else.
    fn counts_more_than(&self, other: &Self) -> bool {
        match (self.by_user, other.by_user) {
            (true, true) => self.since > other.since,
            (false, false) => self.since < other.since,
            (by_user, _) => by_user,
        }
    }
}

type People = BTreeMap<OwnedUserId, AsWhom>;

/// What the other devices say about somebody, by their IDs. Each says it for itself: it can turn out
/// later whose one of them was. Only the last word of each counts, and the ones before are there for the case
/// that somebody else had the device by then.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "WordsWritten")]
struct Words(BTreeMap<String, Vec<Word>>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Word {
    /// When it was heard here first, by the server's clock.
    at: u64,
    /// When it was said, by the server's clock as it was known there.
    said: u64,
    whom: AsWhom,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WordsWritten {
    Each(BTreeMap<String, Vec<Word>>),
    /// Until January 2027 only the best of them.
    One(AsWhom),
}

impl From<WordsWritten> for Words {
    fn from(written: WordsWritten) -> Self {
        Self(match written {
            WordsWritten::Each(each) => each,
            WordsWritten::One(whom) => {
                let word = Word {
                    at: 0,
                    said: 0,
                    whom,
                };
                BTreeMap::from([(String::new(), vec![word])])
            }
        })
    }
}

impl Words {
    /// Only what counts more than what the others say.
    fn best(&self) -> Option<&AsWhom> {
        let whom = self.0.values().filter_map(|all| Some(&all.last()?.whom));
        whom.reduce(|best, one| {
            if one.counts_more_than(best) {
                one
            } else {
                best
            }
        })
    }
}

type Told = BTreeMap<OwnedUserId, Words>;

/// Whether others see what this user has read. The last word counts, on whatever device it was said.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Receipts {
    on: bool,
    /// In milliseconds since 1970.
    at: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    people: People,
    /// When this was said about them, by the server's clock as it's known there.
    #[serde(skip_serializing_if = "Option::is_none")]
    said: Option<u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    blocked: List,
    /// What is muted or archived.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    aside: List,
    /// The same, as this device only heard it, with who told it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    blocked_heard: Hearsay,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    aside_heard: Hearsay,
    /// Those of the devices named there that the user knows, or knew before they signed out.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    vouched: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<OwnedRoomId, let_in::Known>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    timers: BTreeMap<OwnedRoomId, timer::Said>,
    /// The devices of this user that were removed, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    out: BTreeMap<OwnedDeviceId, u64>,
    /// Since when what they said counts no more, if that's earlier.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    out_since: BTreeMap<OwnedDeviceId, u64>,
    /// Those that the user removed on this device. Of the others it only heard.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    out_here: BTreeSet<OwnedDeviceId>,
    /// The name of the key of the backup, if one of these knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    distrusted: Option<String>,
    /// The devices that this user has. The server may have shown a new one somebody else's.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    devices: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipts: Option<Receipts>,
    /// Whom the chats for two are with, and nobody for the groups.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    with: BTreeMap<OwnedRoomId, String>,
    /// The chats that this user deleted, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    gone: BTreeMap<OwnedRoomId, u64>,
    /// The same of invitations.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    declined: BTreeMap<OwnedRoomId, u64>,
    /// With whom the pictures were different, or the same again, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    different: trust::Different,
    /// The messages that whoever wrote them deleted, with their signatures.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    deletions: BTreeMap<OwnedRoomId, Vec<Deletion>>,
    /// What belongs together was sent at this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<u64>,
    /// That was everything, so many parts with this one. The app there can be closed while it still reads
    /// the rest, and the server can keep one of them to itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    parts: Option<usize>,
    /// Beside that: it also says what was deleted since then.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
}

/// With a last one that says how many there are, and how far back they go.
fn as_one_round(mut parts: Vec<Known>, since: u64) -> Vec<Known> {
    parts.push(Known {
        parts: Some(parts.len() + 1),
        since: Some(since),
        ..Known::default()
    });
    let round = Some(now());
    parts.iter_mut().for_each(|part| part.round = round);
    parts
}

fn in_parts<K: Ord + Serialize, V: Serialize>(all: BTreeMap<K, V>) -> Vec<BTreeMap<K, V>> {
    in_parts_of(AT_ONCE, all)
}

/// Names can be long, and then fewer fit.
const BYTES_AT_ONCE: usize = 30_000;

fn in_parts_of<K: Ord + Serialize, V: Serialize>(
    most: usize,
    all: BTreeMap<K, V>,
) -> Vec<BTreeMap<K, V>> {
    let mut parts: Vec<BTreeMap<K, V>> = Vec::new();
    let mut bytes = 0;
    for (one, what) in all {
        let long = |what: &[u8]| what.len() + 2;
        let long = serde_json::to_vec(&(&one, &what)).map_or(0, |what| long(&what));
        bytes += long;
        match parts.last_mut() {
            Some(part) if part.len() < most && bytes <= BYTES_AT_ONCE => {
                part.insert(one, what);
            }
            _ => {
                parts.push(BTreeMap::from([(one, what)]));
                bytes = long;
            }
        }
    }
    parts
}

/// The people in this user's chats whose identity they went on with. Not those whom the others in a group
/// know as somebody else.
async fn contacts(client: &Client) -> Result<People> {
    let (mut all, mut unclear) = (BTreeSet::new(), BTreeSet::new());
    for room in client.joined_rooms() {
        let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
        let there = there.iter().map(|member| member.user_id().to_owned());
        let there: Vec<_> = there.filter(|user| user != room.own_user_id()).collect();
        unclear.extend(let_in::known_otherwise(&room, there.clone()).await?);
        all.extend(there);
    }
    let mut who = People::new();
    for user in all.difference(&unclear) {
        if let Some(known) = known_here(client, user).await? {
            who.insert(user.clone(), known);
        }
    }
    Ok(who)
}

async fn known_here(client: &Client, user: &UserId) -> Result<Option<AsWhom>> {
    let identity = client.encryption().get_user_identity(user).await?;
    let identity = identity.filter(|identity| !identity.needs_approval());
    Ok(identity.and_then(|identity| {
        let (by_user, since, checked) = identity.known_since()?;
        Some(AsWhom {
            name: identity.fingerprint()?,
            by_user,
            since,
            checked,
            earlier: identity.earlier_to_tell(),
            through: identity.heard_from(),
        })
    }))
}

/// Tell the user's other devices which ones were removed. The server could keep that to itself, and
/// then they would go on giving them everything.
pub(crate) async fn tell_who_is_out(client: &Client) -> Result<()> {
    if devices::who_is_out(client).await?.0.is_empty() {
        return Ok(());
    }
    let store = client.state_store();
    // Until January 2027 nobody wrote down who has heard it.
    if store.get_custom_value(SAID).await?.is_some() {
        return say_who_is_out(client).await.map(drop);
    }
    // One that isn't reached now hears it later. Until then it gives the removed one everything.
    note_who_is_out(client).await?;
    say_who_is_out(client).await.map(drop)
}

async fn note_who_is_out(client: &Client) -> Result<()> {
    change_said(client, |said| *said = Some(Said::anew()))
        .await
        .map(drop)
}

/// That has nothing to do with what else they should know: to work that out can take minutes, and can fail.
/// Returns whether all of them have heard it, and when it's said again.
pub(crate) async fn say_who_is_out(client: &Client) -> Result<(bool, Option<Duration>)> {
    // Two at once would each say it.
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let today = surely_now();
    let said = change_said(client, |said| {
        // What's left says that it was said.
        if let Some(said) = said.as_mut().filter(|said| !said.is_lately(today)) {
            said.to.clear();
        }
    });
    let Some(said) = said.await?.filter(|said| said.is_lately(today)) else {
        return Ok((true, None));
    };
    let devices = trust::devices_to_tell(client).await?;
    let (due, rest): (Vec<_>, Vec<_>) = devices
        .iter()
        .partition(|device| said.is_due(&devices::mark(device), today));
    if due.is_empty() {
        let all = rest
            .iter()
            .all(|device| said.was_heard(&devices::mark(device)));
        return Ok((all, said.next(devices.iter().map(devices::mark), today)));
    }
    let mut missed = BTreeSet::new();
    for known in who_is_out(client).await? {
        missed.extend(send(client, due.clone(), &known).await?);
    }
    let reached = due
        .iter()
        .filter(|device| !missed.contains(device.device_id()));
    let reached: Vec<_> = reached.map(|device| devices::mark(device)).collect();
    let now = change_said(client, |now| {
        // Another one can have been removed meanwhile.
        if let Some(now) = now.as_mut().filter(|now| now.at == said.at) {
            reached.iter().for_each(|mark| now.was_said(mark, today));
        }
    })
    .await?;
    let next = now.and_then(|now| now.next(devices.iter().map(devices::mark), today));
    Ok((missed.is_empty(), next))
}

/// Something that is said more than once. An app that is closed right when it gets it doesn't get it from the server a
/// second time.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Said {
    /// Since when it's to be said.
    at: u64,
    /// How often to whom, by their marks, and when it's said again.
    to: BTreeMap<String, (u8, u64)>,
}

/// After half a minute, ten minutes and a day.
const SAY_AGAIN: [u64; 3] = [30 * 1000, 10 * 60 * 1000, DAY];

impl Said {
    fn anew() -> Self {
        Self {
            at: written_down(),
            to: BTreeMap::new(),
        }
    }

    fn is_lately(&self, now: u64) -> bool {
        now.saturating_sub(self.at) < 30 * DAY
    }

    fn is_due(&self, mark: &str, now: u64) -> bool {
        self.to.get(mark).is_none_or(|(often, next)| {
            // Also if the clock was set back since.
            usize::from(*often) <= SAY_AGAIN.len() && (now >= *next || next - now > DAY)
        })
    }

    /// When one of these hears it once more. Whoever was to hear it by now couldn't be reached, and that has a pause of
    /// its own.
    fn next(&self, marks: impl Iterator<Item = String>, now: u64) -> Option<Duration> {
        let to = marks.filter_map(|mark| self.to.get(&mark));
        let to = to.filter(|(often, next)| usize::from(*often) <= SAY_AGAIN.len() && *next > now);
        to.map(|(_, next)| Duration::from_millis(next - now)).min()
    }

    fn was_heard(&self, mark: &str) -> bool {
        self.to.contains_key(mark)
    }

    fn was_said(&mut self, mark: &str, now: u64) {
        let (often, next) = self.to.entry(mark.to_owned()).or_default();
        *next = now + SAY_AGAIN.get(usize::from(*often)).copied().unwrap_or(0);
        *often = often.saturating_add(1);
    }
}

async fn change_said(
    client: &Client,
    change: impl FnOnce(&mut Option<Said>),
) -> Result<Option<Said>> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let store = client.state_store();
    let before = store.get_custom_value(SAID).await?;
    let before = before.and_then(|before| serde_json::from_slice::<Said>(&before).ok());
    let mut said = before.clone();
    change(&mut said);
    match &said {
        _ if said == before => (),
        None => drop(store.remove_custom_value(SAID).await?),
        Some(said) => {
            let said = serde_json::to_vec(said)?;
            store.set_custom_value(SAID, said).await?;
        }
    }
    Ok(said)
}

async fn who_is_out(client: &Client) -> Result<Vec<Known>> {
    let (out, since) = devices::who_is_out(client).await?;
    let here = devices::removed_here(client).await?;
    let backup = client.encryption().symmetric_backup();
    let distrusted = backup.distrusted_key().await?;
    let parts = in_parts(out).into_iter().map(|out| Known {
        out_since: of_these(&since, &out),
        out_here: removed_here(&here, &out),
        out,
        distrusted: distrusted.clone(),
        ..Known::default()
    });
    Ok(parts.collect())
}

/// The same for a message that has to say something else as well: whom the user removed here, then those in `first`,
/// and then the newest, as far as they fit.
pub(crate) async fn who_is_out_in_short(
    client: &Client,
    first: &BTreeSet<String>,
) -> Result<(Out, Out, BTreeSet<OwnedDeviceId>)> {
    let (out, since) = devices::who_is_out(client).await?;
    let here = devices::removed_here(client).await?;
    let out = in_short(out, &here, first);
    let (since, here) = (of_these(&since, &out), removed_here(&here, &out));
    Ok((out, since, here))
}

type Out = BTreeMap<OwnedDeviceId, u64>;

fn in_short(out: Out, here: &BTreeSet<OwnedDeviceId>, first: &BTreeSet<String>) -> Out {
    const BYTES: usize = 5_000;
    let mut out: Vec<_> = out.into_iter().collect();
    out.sort_by_key(|(id, at)| {
        (
            !here.contains(id),
            !first.contains(id.as_str()),
            u64::MAX - at,
        )
    });
    let mut left = BYTES;
    out.retain(|(id, _)| {
        let takes = id.as_str().len() + 20;
        let fits = takes <= left;
        left -= if fits { takes } else { 0 };
        fits
    });
    out.into_iter().collect()
}

fn removed_here(
    here: &BTreeSet<OwnedDeviceId>,
    out: &BTreeMap<OwnedDeviceId, u64>,
) -> BTreeSet<OwnedDeviceId> {
    let here = here.iter().filter(|id| out.contains_key(*id));
    here.cloned().collect()
}

fn of_these(
    since: &BTreeMap<OwnedDeviceId, u64>,
    out: &BTreeMap<OwnedDeviceId, u64>,
) -> BTreeMap<OwnedDeviceId, u64> {
    let since = since.iter().filter(|(id, _)| out.contains_key(*id));
    since.map(|(id, at)| (id.clone(), *at)).collect()
}

fn about(room: &RoomId, group: Vec<let_in::Known>) -> impl Iterator<Item = Known> {
    group.into_iter().map(move |part| Known {
        groups: BTreeMap::from([(room.to_owned(), part)]),
        ..Known::default()
    })
}

/// Everything that a new device should know, in parts that fit into a message.
async fn all(client: &Client) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    let (out, since) = devices::who_is_out(client).await?;
    let here = devices::removed_here(client).await?;
    let mut out = in_parts(out).into_iter();
    // Those that are left go together with those that were removed, so that nobody hears only the one.
    let some = out.next().unwrap_or_default();
    for out in out {
        parts.push(Known {
            out_since: of_these(&since, &out),
            out_here: removed_here(&here, &out),
            out,
            ..Known::default()
        });
    }
    parts.push(Known {
        out_since: of_these(&since, &some),
        out_here: removed_here(&here, &some),
        out: some,
        devices: devices::seen_here(client).await?,
        distrusted: client
            .encryption()
            .symmetric_backup()
            .distrusted_key()
            .await?,
        ..Known::default()
    });
    for people in in_parts(contacts(client).await?) {
        parts.push(Known {
            people,
            said: Some(crate::clock::heard_at()),
            ..Known::default()
        });
    }
    for different in in_parts(those_who_are_different(client).await) {
        parts.push(Known {
            different,
            ..Known::default()
        });
    }
    parts.extend(lists(client).await?);
    let (mut timers, mut with) = (BTreeMap::new(), BTreeMap::new());
    for room in client.joined_rooms() {
        let id = room.room_id().to_owned();
        if let Some(known) = rooms::known_with(&room).await? {
            with.insert(id.clone(), known);
        }
        match timer::said(&room).await {
            Ok(said) => timers.extend(said.map(|said| (id.clone(), said))),
            Err(error) => tracing::warn!("How long messages stay can't be read: {error}"),
        }
        match let_in::known(&room, true).await {
            Ok((group, _)) => parts.extend(about(&id, group)),
            // This one waits. The rest doesn't.
            Err(error) => {
                tracing::info!("A new device hears later who belongs in a group: {error}");
                if let Err(error) = let_in::tell_all_again(&room).await {
                    tracing::warn!("What this device knows about a group can't be read: {error}");
                }
                change_unheard(client, |all| {
                    all.groups.insert(id, written_down());
                    all.only = None;
                })
                .await?;
            }
        }
    }
    for with in in_parts(with) {
        parts.push(Known {
            with,
            ..Known::default()
        });
    }
    for timers in in_parts(timers) {
        parts.push(Known {
            timers,
            ..Known::default()
        });
    }
    Ok(parts)
}

/// Tell those of the user's approved devices that this one hasn't told yet. To be called whenever they
/// change, and now and then, because the server may not have taken it. Returns whether all were reached.
/// The user still has to say whether the `unclear` ones are theirs.
pub(crate) async fn tell_new_ones(
    client: &Client,
    devices: &[&Device],
    unclear: &[&Device],
) -> Result<bool> {
    let store = client.state_store();
    let mut names: BTreeSet<_> = devices.iter().map(|device| devices::mark(device)).collect();
    let told: Option<BTreeSet<String>> = match store.get_custom_value(TOLD).await? {
        Some(told) => Some(serde_json::from_slice(&told)?),
        // This device isn't new, only its app is. None of them has heard anything from it, nor it from them.
        None if store.get_custom_value(NEW).await?.is_none() => {
            note_absence(client, now().saturating_sub(LONG_AGO)).await?;
            Some(BTreeSet::new())
        }
        None => None,
    };
    if told.is_none() {
        names.extend(unclear.iter().map(|device| devices::mark(device)));
    }
    let mut all_know = true;
    // Those that were there before this one know at least as much.
    if let Some(told) = &told {
        let new = devices
            .iter()
            .copied()
            .filter(|device| !told.contains(&devices::mark(device)));
        let (out, new): (Vec<_>, Vec<_>) = new.partition(|device| device.is_blacklisted());
        // One that wasn't reached isn't told yet, and neither is one that may come back.
        for device in out {
            names.remove(&devices::mark(device));
        }
        if !new.is_empty() {
            for missed in tell(client, &new).await? {
                all_know = false;
                let missed = new.iter().find(|device| *device.device_id() == missed);
                if let Some(device) = missed {
                    names.remove(&devices::mark(device));
                }
            }
        }
    }
    if told.as_ref() != Some(&names) {
        store
            .set_custom_value(TOLD, serde_json::to_vec(&names)?)
            .await?;
    }
    Ok(all_know)
}

/// This device was away since then, and the server hasn't kept all that was said meanwhile.
pub(crate) async fn note_absence(client: &Client, since: u64) -> Result<()> {
    let _turn = NEW_TURN.lock().await;
    note_absence_in_turn(client, since).await
}

async fn note_absence_in_turn(client: &Client, since: u64) -> Result<()> {
    let store = client.state_store();
    let before = store.get_custom_value(ASK_SINCE).await?;
    let before = before.and_then(|before| serde_json::from_slice::<ToAsk>(&before).ok());
    // If it isn't through with an earlier one yet, that is asked with this. Those that it asked already
    // are asked again: their answers may be among what is gone from the server by now.
    let to_ask = ToAsk::anew(before, since, written_down());
    store
        .set_custom_value(ASK_SINCE, serde_json::to_vec(&to_ask)?)
        .await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct New {
    /// Until 1 January 2027, by one clock.
    #[serde(default)]
    since: u64,
    #[serde(default)]
    at: Option<Moment>,
    asked: u8,
    /// How many parts were read, by who sent them and when.
    #[serde(default)]
    read: BTreeMap<String, Parts>,
    /// Others were there before it.
    #[serde(default)]
    has_others: bool,
    /// The marks of these.
    #[serde(default)]
    others: BTreeSet<String>,
    /// The user knows that they say nothing.
    #[serde(default)]
    told: bool,
}

/// Whether others know better than this one. The first device of an account knows best, and if the server
/// hides them from a new one, that one asks the user a little more.
pub(crate) async fn is_new(client: &Client) -> Result<bool> {
    let new = client.state_store().get_custom_value(NEW).await?;
    let Some(new) = new else { return Ok(false) };
    Ok(serde_json::from_slice::<New>(&new)?.has_others)
}

/// Whether the others may still be saying what they know, by themselves. That takes minutes, and what the user
/// has to be asked about can wait for so long.
pub(crate) async fn is_being_told(client: &Client) -> Result<bool> {
    let new = client.state_store().get_custom_value(NEW).await?;
    let Some(new) = new else { return Ok(false) };
    let new = serde_json::from_slice::<New>(&new)?;
    Ok(new.has_others && new.asked < ASKS_WHEN_NEW)
}

/// Whether this device was away for longer than the server keeps what the others said, and not all of them have said it
/// again.
pub(crate) async fn is_back_after_long(client: &Client) -> bool {
    let waits = client.state_store().get_custom_value(ASK_SINCE).await;
    waits.is_ok_and(|waits| waits.is_some())
}

/// One that said nothing for weeks is there again.
async fn it_speaks(client: &Client, by: &str) -> Result<()> {
    let _turn = NEW_TURN.lock().await;
    let store = client.state_store();
    let to_ask = store.get_custom_value(ASK_SINCE).await?;
    if let Some(mut to_ask) = to_ask.and_then(|all| serde_json::from_slice::<ToAsk>(&all).ok())
        && to_ask.it_speaks(by, Moment::now())
    {
        let to_ask = serde_json::to_vec(&to_ask)?;
        store.set_custom_value(ASK_SINCE, to_ask).await?;
    }
    Ok(())
}

/// How long until the others are asked the next time, if anything is still to come from them.
pub(crate) async fn next_question(client: &Client) -> Option<Duration> {
    if matches!(is_being_told(client).await, Ok(true)) {
        return Some(Duration::from_millis(BY_THEMSELVES));
    }
    let store = client.state_store();
    let waits = store.get_custom_value(ASK_SINCE).await.ok().flatten();
    let waits = waits.and_then(|waits| serde_json::from_slice::<ToAsk>(&waits).ok())?;
    (!waits.sleeps()).then_some(Duration::from_secs(15 * 60))
}

/// One more part was read. Once a device has said everything, and all of it has come, this one isn't new
/// any more.
async fn note_part(client: &Client, by: &str, round: u64, last: Last) -> Result<()> {
    let _turn = NEW_TURN.lock().await;
    let store = client.state_store();
    let to_ask = store.get_custom_value(ASK_SINCE).await?;
    if let Some(mut to_ask) = to_ask.and_then(|all| serde_json::from_slice::<ToAsk>(&all).ok())
        && to_ask.read_a_part(by, round, last)
    {
        let to_ask = serde_json::to_vec(&to_ask)?;
        store.set_custom_value(ASK_SINCE, to_ask).await?;
    }
    let new = store.get_custom_value(NEW).await?;
    let Some(mut new) = new.and_then(|new| serde_json::from_slice::<New>(&new).ok()) else {
        return Ok(());
    };
    let read = new.read.entry(format!("{by} {round}")).or_default();
    if read.add(last) {
        store.remove_custom_value(NEW).await?;
        return Ok(());
    }
    store
        .set_custom_value(NEW, serde_json::to_vec(&new)?)
        .await?;
    Ok(())
}

/// This device was approved just now. The others tell it by themselves what they know, once each. If the
/// app is closed before it has read that, nobody says it again.
pub(crate) async fn has_just_come(client: &Client, others: BTreeSet<String>) -> Result<()> {
    let _turn = NEW_TURN.lock().await;
    let new = serde_json::to_vec(&New {
        since: written_down(),
        at: Some(Moment::now()),
        asked: 0,
        read: BTreeMap::new(),
        has_others: !others.is_empty(),
        others,
        told: false,
    })?;
    client.state_store().set_custom_value(NEW, new).await?;
    Ok(())
}

/// So long they have for it.
const BY_THEMSELVES: u64 = 2 * 60 * 1000;
/// After so many times it's asked once a day, and the user hears of it. A server that lets nothing through
/// from one device to another would only have to do that for ten minutes otherwise, and nobody would know that
/// this one has never heard who was removed or blocked, and whose pictures were compared.
const ASKS_WHEN_NEW: u8 = 4;
/// One with an older app never says that it's through, and one can lie in a drawer.
const NOBODY_SAYS_ANYTHING: u64 = 30 * DAY;

/// The other devices say all that they know once more.
pub(crate) async fn ask_for_all(client: &Client) -> Result<()> {
    note_absence(client, now().saturating_sub(LONG_AGO)).await
}

impl New {
    /// How long after it came it's asked the next time.
    fn next(&self) -> u64 {
        let asked = u64::from(self.asked);
        let quick = u64::from(ASKS_WHEN_NEW);
        if asked < quick {
            BY_THEMSELVES * (asked + 1)
        } else {
            DAY * (asked - quick + 1)
        }
    }

    /// Whether nothing more is to come. That can't be taken back, so `waits` is by the clock that says less. `others` is how many there are to ask, and `are_out` whether the user
    /// removed all that were there.
    fn is_over(&self, waits: u64, others: usize, are_out: bool) -> bool {
        match (self.has_others, others) {
            // Never without a word, however long it seems to be.
            (true, 1..) => self.told && waits > NOBODY_SAYS_ANYTHING,
            // Without that, the server may be hiding them.
            (true, 0) => are_out || self.told && waits > NOBODY_THERE,
            (false, _) => self.asked >= ASKS_WHEN_NEW || waits > NOBODY_THERE,
        }
    }

    /// Whether the user is to hear that the others say nothing. Here `waits` is by the clock that says more: a server
    /// that doesn't tell its time would put it off for good otherwise.
    fn is_strange(&self, waits: u64, others: usize) -> bool {
        // An answer to the last question can still come.
        let has_asked = others == 0 || self.asked >= ASKS_WHEN_NEW;
        self.has_others
            && !self.told
            && has_asked
            && waits > BY_THEMSELVES * (u64::from(ASKS_WHEN_NEW) + 1)
    }
}

/// Whether the user is to hear that the other devices say nothing.
async fn ask_if_new(client: &Client) -> Result<bool> {
    let _turn = NEW_TURN.lock().await;
    let store = client.state_store();
    let new = store.get_custom_value(NEW).await?;
    let Some(mut new) = new.and_then(|new| serde_json::from_slice::<New>(&new).ok()) else {
        return Ok(false);
    };
    let now = Moment::now();
    let at = new.at.unwrap_or(Moment::of(new.since)).not_to_come(now);
    if new.at != Some(at) {
        new.at = Some(at);
        store
            .set_custom_value(NEW, serde_json::to_vec(&new)?)
            .await?;
    }
    let waits = at.at_most(now);
    let others = trust::devices_to_tell(client).await?.len();
    let are_out = !new.others.is_empty() && devices::are_all_out(client, &new.others).await?;
    if new.is_over(at.at_least(now), others, are_out) {
        store.remove_custom_value(NEW).await?;
        return Ok(false);
    }
    let is_strange = new.is_strange(waits, others);
    if others > 0 && waits > new.next() {
        let long_ago = crate::disappearing::now().saturating_sub(LONG_AGO);
        note_absence_in_turn(client, long_ago).await?;
        new.asked = new.asked.saturating_add(1);
        store
            .set_custom_value(NEW, serde_json::to_vec(&new)?)
            .await?;
    }
    Ok(is_strange)
}

/// The user has read that nobody says anything.
pub(crate) async fn note_told(client: &Client) -> Result<()> {
    let _turn = NEW_TURN.lock().await;
    let store = client.state_store();
    let new = store.get_custom_value(NEW).await?;
    if let Some(mut new) = new.and_then(|new| serde_json::from_slice::<New>(&new).ok()) {
        new.told = true;
        store
            .set_custom_value(NEW, serde_json::to_vec(&new)?)
            .await?;
    }
    Ok(())
}

/// Ask the user's other devices, if that's still to be done. Says whether the user is to hear that they
/// don't answer.
pub(crate) async fn ask_what_happened(client: &Client) -> Result<bool> {
    let nobody_answers = ask_if_new(client).await?;
    // That's to be said whatever happens to the rest.
    if let Err(error) = ask_since(client).await {
        tracing::warn!("Couldn't ask what happened meanwhile, it's tried again: {error}");
    }
    Ok(nobody_answers)
}

async fn ask_since(client: &Client) -> Result<()> {
    hear_early_deletions(client).await?;
    let store = client.state_store();
    let (to_ask, is_new) = {
        let _turn = NEW_TURN.lock().await;
        let is_new = store.get_custom_value(NEW).await?.is_some();
        (store.get_custom_value(ASK_SINCE).await?, is_new)
    };
    let Some(to_ask) = to_ask else { return Ok(()) };
    let mut to_ask: ToAsk = serde_json::from_slice(&to_ask)?;
    let devices = trust::devices_to_tell(client).await?;
    if devices.is_empty() && to_ask.waits_for_somebody(surely_now()) {
        return Ok(());
    }
    // A new device asks by itself until somebody has said everything.
    if !is_new {
        to_ask.ask_again(Moment::now());
    }
    let left = devices
        .iter()
        .filter(|device| !to_ask.asked.contains(&devices::mark(device)));
    let left: Vec<_> = left.collect();
    if !left.is_empty() && to_ask.tries < ASKS {
        let ask = Ask {
            since: to_ask.since,
        };
        // Nobody waits for this meanwhile: what the others say comes at the same time.
        let missed = send_as(client, left.clone(), ASK, &ask).await?;
        let reached = left
            .iter()
            .filter(|device| !missed.iter().any(|id| id == device.device_id()));
        to_ask
            .asked
            .extend(reached.map(|device| devices::mark(device)));
        // Those that it missed again next time, but not the others, who would answer with everything once more.
        to_ask.tries += 1;
        to_ask.at = Some(Moment::now());
        let _turn = NEW_TURN.lock().await;
        let now = store.get_custom_value(ASK_SINCE).await?;
        if let Some(now) = now.and_then(|now| serde_json::from_slice::<ToAsk>(&now).ok())
            && to_ask.goes_on_from(now)
        {
            store
                .set_custom_value(ASK_SINCE, serde_json::to_vec(&to_ask)?)
                .await?;
        }
        return Ok(());
    }
    // An answer that is cut short, because the app was closed here or there, is no answer.
    let marks = devices.iter().map(|device| devices::mark(device));
    if to_ask.is_through(marks) {
        let _turn = NEW_TURN.lock().await;
        let now = store.get_custom_value(ASK_SINCE).await?;
        // It may have been away once more since.
        if now.is_some_and(|now| {
            serde_json::from_slice::<ToAsk>(&now).is_ok_and(|now| to_ask.goes_on_from(now))
        }) {
            store.remove_custom_value(ASK_SINCE).await?;
        }
    }
    Ok(())
}

/// How often one that isn't reached is asked.
const ASKS: u8 = 20;
/// So often those are asked once more that haven't said everything. One can lie in a drawer for weeks.
const ONCE_MORE: u8 = 9;
/// For so long it goes on looking for one to ask.
const NOBODY_THERE: u64 = 7 * DAY;

#[derive(Serialize, Deserialize)]
struct ToAsk {
    since: u64,
    /// The marks of those that were.
    asked: BTreeSet<String>,
    tries: u8,
    /// When it was written down, see [`written_down`].
    #[serde(default)]
    noted: u64,
    /// The marks of those of which all has come that they said.
    #[serde(default)]
    heard: BTreeSet<String>,
    /// As with [`New::read`].
    #[serde(default)]
    read: BTreeMap<String, Parts>,
    /// When one was asked last, and how often they were asked once more.
    #[serde(default)]
    at: Option<Moment>,
    #[serde(default)]
    again: u8,
}

/// How many parts there were, if this was the last one, and since when it says what was deleted.
type Last = (Option<usize>, Option<u64>);

/// How many were read. The server can hand out the last one before others, so what that one says is kept.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(from = "NotedParts")]
struct Parts {
    read: usize,
    last: Last,
}

/// Until 2 January 2027 it was only the number.
#[derive(Deserialize)]
#[serde(untagged)]
enum NotedParts {
    Read(usize),
    All { read: usize, last: Last },
}

impl From<NotedParts> for Parts {
    fn from(noted: NotedParts) -> Self {
        match noted {
            NotedParts::Read(read) => Self {
                read,
                ..Self::default()
            },
            NotedParts::All { read, last } => Self { read, last },
        }
    }
}

impl Parts {
    /// One more was read. Says whether those were all.
    fn add(&mut self, (parts, since): Last) -> bool {
        self.read += 1;
        self.last = (self.last.0.or(parts), self.last.1.or(since));
        self.last.0.is_some_and(|parts| self.read >= parts)
    }
}

impl ToAsk {
    /// Says whether there's something to note.
    fn read_a_part(&mut self, by: &str, round: u64, last: Last) -> bool {
        if self.heard.contains(by) {
            return false;
        }
        let name = format!("{by} {round}");
        // Another device that makes up rounds fills nothing here.
        if !self.read.contains_key(&name) && self.read.len() >= 100 {
            return false;
        }
        let read = self.read.entry(name).or_default();
        let all = read.add(last);
        if all && read.last.1.is_some_and(|since| since <= self.since) {
            self.heard.insert(by.to_owned());
        }
        true
    }

    /// With what came while this one asked. Not if it was away once more meanwhile.
    fn goes_on_from(&mut self, now: Self) -> bool {
        let is_the_same = (self.since, self.noted) == (now.since, now.noted);
        (self.heard, self.read) = (now.heard, now.read);
        is_the_same
    }

    /// After two minutes, four, six and eight, and then after a day, two days, four and so on.
    fn ask_again(&mut self, now: Moment) {
        if self.at.is_none() && self.asked.is_empty() {
            return;
        }
        let at = self.at.unwrap_or(Moment::of(0));
        let pause = match self.again {
            often @ ..ASKS_WHEN_NEW => BY_THEMSELVES * (u64::from(often) + 1),
            often => DAY << (often - ASKS_WHEN_NEW).min(5),
        };
        if self.again < ONCE_MORE && at.at_most(now) > pause {
            self.asked = self.heard.clone();
            self.again += 1;
            self.tries = 0;
        }
    }

    fn is_through(&self, mut devices: impl Iterator<Item = String>) -> bool {
        devices.all(|device| self.heard.contains(&device))
    }

    /// Nobody is asked any more, until one of the others says anything.
    fn sleeps(&self) -> bool {
        self.again >= ONCE_MORE && self.tries > 0
    }

    fn it_speaks(&mut self, by: &str, now: Moment) -> bool {
        let was_asked_lately = self.at.is_some_and(|at| at.at_most(now) < DAY);
        if !self.sleeps() || was_asked_lately || self.heard.contains(by) {
            return false;
        }
        self.tries = 0;
        // Nor is it in there if nothing that was sent to it got out.
        self.asked.remove(by);
        true
    }

    fn anew(before: Option<Self>, since: u64, now: u64) -> Self {
        Self {
            since: before.map_or(since, |before| before.since.min(since)),
            asked: BTreeSet::new(),
            tries: 0,
            noted: now,
            heard: BTreeSet::new(),
            read: BTreeMap::new(),
            at: None,
            again: 0,
        }
    }

    /// If there's no other device: maybe the server doesn't show them right now.
    fn waits_for_somebody(&self, now: u64) -> bool {
        now.saturating_sub(self.noted) < NOBODY_THERE
    }
}

#[derive(Serialize, Deserialize)]
struct Ask {
    since: u64,
}

/// Another device of this user was away since then.
async fn answer(client: &Client, message: &ToDeviceMessage) -> Result<()> {
    let Some(by) = trust::own_device_of(client, message).await else {
        tracing::warn!("Somebody else asks what this user knows");
        return Ok(());
    };
    it_speaks(client, &devices::mark(&by)).await?;
    let Some(Ask { since }) = message.raw.get_field::<Ask>("content")? else {
        return Ok(());
    };
    let whom = (
        client.device_id().map(ToOwned::to_owned),
        devices::mark(&by),
    );
    if was_just_answered(&whom, since) {
        return Ok(());
    }
    // Their clocks differ a little, and what was just on its way then may never have come.
    let far = since.saturating_sub(DAY);
    let mut parts = all(client).await?;
    parts.extend(gone_since(client, far).await?);
    for part in as_one_round(parts, far) {
        // It asks again if something is missing, and then it hears everything.
        if !send(client, vec![&by], &part).await?.is_empty() {
            return Ok(());
        }
    }
    if let Err(error) = trust::give_backup_key_again(client, &by).await {
        tracing::info!("A device that was away doesn't get the backup's key now: {error}");
    }
    let mut answered = answered().lock().expect("not poisoned");
    let last = answered.remove(&whom);
    answered.insert(whom, Answered::once_more(last, since));
    Ok(())
}

/// What this one answered to another device.
struct Answered {
    /// About which time.
    since: u64,
    at: Instant,
    /// When it began to count, and how many there were since then.
    began: Instant,
    often: u8,
}

impl Answered {
    fn once_more(last: Option<Self>, since: u64) -> Self {
        let now = Instant::now();
        let last = last.filter(|last| last.began.elapsed() < A_WHILE);
        Self {
            since,
            at: now,
            began: last.as_ref().map_or(now, |last| last.began),
            often: last.map_or(1, |last| last.often.saturating_add(1)),
        }
    }
}

/// So many answers it gives in this time. Each one is everything that this device knows, and whoever asks again and
/// again keeps it from hearing the others.
const ANSWERS: u8 = 6;
const A_WHILE: Duration = Duration::from_secs(10 * 60);

/// So many wait for an answer.
const QUESTIONS: usize = 32;

type Whom = (Option<OwnedDeviceId>, String);

fn answered() -> &'static std::sync::Mutex<HashMap<Whom, Answered>> {
    static ANSWERED: LazyLock<std::sync::Mutex<HashMap<Whom, Answered>>> =
        LazyLock::new(Default::default);
    &ANSWERED
}

/// A phone that lay in a drawer gets a month's questions at once, and one answer is enough for all.
fn was_just_answered(whom: &Whom, since: u64) -> bool {
    let answered = answered().lock().expect("not poisoned");
    answered.get(whom).is_some_and(|last| {
        last.since <= since && last.at.elapsed() < Duration::from_secs(90)
            || last.often >= ANSWERS && last.began.elapsed() < A_WHILE
    })
}

/// The chats that this user deleted since then, and the messages that whoever wrote them deleted.
async fn gone_since(client: &Client, since: u64) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    for gone in in_parts(crate::gone::since(client, since).await?) {
        parts.push(Known {
            gone,
            ..Known::default()
        });
    }
    for declined in in_parts(crate::gone::declined_since(client, since).await?) {
        parts.push(Known {
            declined,
            ..Known::default()
        });
    }
    if let (Some(cache), Ok(at)) = (client.event_cache(), since.try_into()) {
        for room in client.joined_rooms() {
            let at = MilliSecondsSinceUnixEpoch(at);
            let deletions = cache.deletions_since(&room, at).await.map_err(internal)?;
            for some in deletions.chunks(DELETIONS_AT_ONCE) {
                parts.push(Known {
                    deletions: BTreeMap::from([(room.room_id().to_owned(), some.to_vec())]),
                    ..Known::default()
                });
            }
        }
    }
    Ok(parts)
}

/// Whom the user blocked, and what they muted or archived.
async fn lists(client: &Client) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    let (people, heard) = blocked::all(client).await?;
    let (marks, aside_heard) = aside::all(client).await?;
    let tellers = &lists::tellers(&heard) | &lists::tellers(&aside_heard);
    let vouched = devices::vouch_for(client, tellers).await?;
    for blocked in in_parts(people) {
        parts.push(Known {
            blocked,
            ..Known::default()
        });
    }
    for blocked_heard in in_parts_of(HEARSAY_AT_ONCE, heard) {
        parts.push(Known {
            vouched: &lists::tellers(&blocked_heard) & &vouched,
            blocked_heard,
            ..Known::default()
        });
    }
    if let Some((on, at)) = aside::receipts_said_here(&marks) {
        parts.push(Known {
            receipts: Some(Receipts { on, at }),
            ..Known::default()
        });
    }
    for aside in in_parts(marks) {
        parts.push(Known {
            aside,
            ..Known::default()
        });
    }
    for aside_heard in in_parts_of(HEARSAY_AT_ONCE, aside_heard) {
        parts.push(Known {
            vouched: &lists::tellers(&aside_heard) & &vouched,
            aside_heard,
            ..Known::default()
        });
    }
    Ok(parts)
}

/// Those that didn't get all of it.
///
/// The server knows what the user deleted before that, and only the older devices know that it was. It could
/// show it to the new one.
async fn tell(client: &Client, devices: &[&Device]) -> Result<BTreeSet<OwnedDeviceId>> {
    let mut missed = BTreeSet::new();
    let mut parts = all(client).await?;
    // A day more, because their clocks differ a little.
    let since = now().saturating_sub(LONG_AGO + DAY);
    parts.extend(gone_since(client, since).await?);
    let mut devices = devices.to_vec();
    for part in as_one_round(parts, since) {
        let not = send(client, devices.clone(), &part).await?;
        // Without one part the rest says nothing, and all of it goes again later.
        devices.retain(|device| !not.iter().any(|id| id == device.device_id()));
        missed.extend(not);
        if devices.is_empty() {
            break;
        }
    }
    Ok(missed)
}

/// Those that it didn't reach.
async fn send(client: &Client, devices: Vec<&Device>, known: &Known) -> Result<Vec<OwnedDeviceId>> {
    if known.out.is_empty() {
        let with = with_who_is_out(client, known).await?;
        return send_as(client, devices, KIND, &with).await;
    }
    send_as(client, devices, KIND, known).await
}

/// The newest removals go along with everything else. By itself that is said a few times only, and the server sees when:
/// it could drop just these, and the others would go on giving a removed device everything.
async fn with_who_is_out(client: &Client, known: &Known) -> Result<Value> {
    const MOST: usize = 10;
    let (out, since) = devices::who_is_out(client).await?;
    let here = devices::removed_here(client).await?;
    let mut newest: Vec<_> = out.into_iter().collect();
    // First those that the user removed here. The removed one could have told another device of many that never were.
    newest.sort_by_key(|(id, at)| (!here.contains(id), std::cmp::Reverse(*at)));
    newest.truncate(MOST);
    let out = newest.into_iter().collect();
    let who = Known {
        out_since: of_these(&since, &out),
        out_here: removed_here(&here, &out),
        out,
        ..Known::default()
    };
    let (mut all, who) = (serde_json::to_value(known)?, serde_json::to_value(&who)?);
    if let (Value::Object(all), Value::Object(who)) = (&mut all, who) {
        all.extend(who);
    }
    Ok(all)
}

pub(crate) async fn send_as(
    client: &Client,
    devices: Vec<&Device>,
    kind: &str,
    content: &impl Serialize,
) -> Result<Vec<OwnedDeviceId>> {
    // The server can have taken its time with what was sent before this.
    let (devices, not) = devices::may_hear(client, devices).await?;
    if devices.is_empty() {
        return Ok(not);
    }
    let content: Raw<AnyToDeviceEventContent> = Raw::new(content)?.cast_unchecked();
    let strategy = CollectStrategy::IdentityBasedStrategy;
    let missed = client
        .encryption()
        .encrypt_and_send_raw_to_device(devices, kind, content, strategy)
        .await?;
    if !missed.is_empty() {
        tracing::warn!(
            "{} devices don't hear what this one knows yet",
            missed.len()
        );
    }
    let missed = missed.into_iter().map(|(_, device)| device);
    Ok(missed.chain(not).collect())
}

/// What can't be read right now keeps nothing else from the other devices.
async fn those_who_are_different(client: &Client) -> trust::Different {
    let all = crate::error::patiently(|| trust::all_different(client)).await;
    all.unwrap_or_else(|error| {
        tracing::error!("With whom pictures were different can't be read: {error}");
        Default::default()
    })
}

/// The user went on with somebody's new identity here, so all their devices do.
pub(crate) async fn tell_about(client: &Client, user: &UserId) -> Result<()> {
    note_about(client, user).await?;
    tell_what_is_unheard(client).await
}

/// The other devices have to hear about this person, also if the app is closed before they do.
pub(crate) async fn note_about(client: &Client, user: &UserId) -> Result<()> {
    change_unheard(client, |all| {
        all.people.insert(user.to_owned(), written_down());
        all.only = None;
    })
    .await
    .map(drop)
}

/// This device knows more about who belongs in a group. The others hear it encrypted once a device of this
/// user was removed, because they don't believe their own signed words any more then.
pub(crate) async fn tell_about_group(client: &Client, room: &RoomId) -> Result<()> {
    change_unheard(client, |all| {
        all.groups.insert(room.to_owned(), written_down());
        all.only = None;
    })
    .await?;
    tell_soon(client);
    Ok(())
}

/// The user blocked somebody, or muted or archived a chat. Once a device of theirs was removed, the others don't
/// believe what is signed about that in the account.
pub(crate) async fn tell_about_lists(client: &Client) -> Result<()> {
    note_lists(client).await?;
    // Not in two seconds: the signed list goes out at the same time, and the others would put their own in its place.
    // Only whoever goes through many of them one after the other waits, since each time all of it goes out.
    let last = LISTS_TOLD
        .lock()
        .expect("not poisoned")
        .insert(aside::account(client), Instant::now());
    if last.is_some_and(|last| last.elapsed() < Duration::from_secs(2)) {
        tell_soon(client);
        return Ok(());
    }
    let client = client.clone();
    tokio::spawn(async move {
        if let Err(error) = tell_what_is_unheard(&client).await {
            tracing::info!("The other devices hear later who is blocked: {error}");
        }
    });
    Ok(())
}

/// When the lists were told last, by the account and device.
static LISTS_TOLD: std::sync::Mutex<BTreeMap<Option<aside::Account>, Instant>> =
    std::sync::Mutex::new(BTreeMap::new());

/// The account has another list than this device, so another one may have missed what was said here. Not if it was just
/// said.
pub(crate) async fn tell_about_lists_again(client: &Client) -> Result<()> {
    let last = LISTS_TOLD
        .lock()
        .expect("not poisoned")
        .get(&aside::account(client))
        .copied();
    if last.is_some_and(|last| last.elapsed() < Duration::from_secs(10)) {
        return Ok(());
    }
    tell_about_lists(client).await
}

/// Another device has signed something newer than what is known here. It says so encrypted as well, and that can come a
/// moment later. Whoever writes the own list back at once undoes at the server what the user has just said there.
pub(crate) fn says_newer(signed: &List, here: &List) -> bool {
    let is_newer = |(what, there): (&String, &crate::lists::Since)| {
        here.get(what).is_none_or(|known| known.at < there.at)
    };
    signed.iter().any(is_newer)
}

/// How often, and how long it waits for that.
pub(crate) const HEAR_IT_FIRST: (u8, Duration) = (8, Duration::from_secs(2));

/// The others hear it when the app starts, if not before.
pub(crate) async fn note_lists(client: &Client) -> Result<()> {
    let note = |all: &mut Unheard| {
        all.lists = Some(written_down());
        all.only = None;
    };
    change_unheard(client, note).await.map(drop)
}

/// The same about all of them.
pub(crate) async fn tell_about_all_groups(client: &Client) -> Result<()> {
    // This is called when a device is out, also if that is finished only after the app was closed.
    note_who_is_out(client).await?;
    let mut groups = Vec::new();
    for room in client.joined_rooms() {
        let_in::tell_all_again(&room).await?;
        groups.push(room.room_id().to_owned());
    }
    change_unheard(client, |all| {
        all.groups
            .extend(groups.into_iter().map(|room| (room, written_down())));
        all.lists = Some(written_down());
        all.only = None;
    })
    .await?;
    tell_soon(client);
    Ok(())
}

/// Whatever else is new in the next two seconds goes with it.
fn tell_soon(client: &Client) {
    static WAITING: LazyLock<std::sync::Mutex<BTreeSet<Option<aside::Account>>>> =
        LazyLock::new(Default::default);
    let own = aside::account(client);
    if !WAITING.lock().expect("not poisoned").insert(own.clone()) {
        return;
    }
    let client = client.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        WAITING.lock().expect("not poisoned").remove(&own);
        if let Err(error) = say_who_is_out(&client).await {
            tracing::info!("The other devices hear later who was removed: {error}");
        }
        if let Err(error) = tell_what_is_unheard(&client).await {
            tracing::info!("The other devices hear later who belongs in a group: {error}");
        }
    });
}

/// What not all of the user's devices have heard yet, and since when.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Unheard {
    /// Whom the user accepted or compared here.
    #[serde(default)]
    people: BTreeMap<OwnedUserId, u64>,
    /// The groups of which this device knows more than before.
    #[serde(default)]
    groups: BTreeMap<OwnedRoomId, u64>,
    /// Whom the user blocked, or what they muted or archived.
    #[serde(default)]
    lists: Option<u64>,
    /// Those that missed it. The others have it.
    #[serde(default)]
    only: Option<BTreeSet<OwnedDeviceId>>,
}

async fn change_unheard(client: &Client, change: impl FnOnce(&mut Unheard)) -> Result<Unheard> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let store = client.state_store();
    let before = store.get_custom_value(UNHEARD).await?;
    let before = before.and_then(|before| serde_json::from_slice::<Unheard>(&before).ok());
    let before = before.unwrap_or_default();
    let mut all = before.clone();
    change(&mut all);
    if all != before {
        store
            .set_custom_value(UNHEARD, serde_json::to_vec(&all)?)
            .await?;
    }
    Ok(all)
}

/// Until all of them have it, also if the app is closed before that. Without it they'd ask the user once more.
pub(crate) async fn tell_what_is_unheard(client: &Client) -> Result<()> {
    // Two at once would each say all of it.
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    // One that never comes back isn't told for ever.
    let today = surely_now();
    let lately = |at: u64| today.saturating_sub(at) < 30 * DAY;
    let all = change_unheard(client, |all| {
        all.people.retain(|_, at| lately(*at));
        all.groups.retain(|_, at| lately(*at));
        all.lists = all.lists.filter(|at| lately(*at));
    })
    .await?;
    if all.people.is_empty() && all.groups.is_empty() && all.lists.is_none() {
        return Ok(());
    }
    let mut devices = trust::devices_to_tell(client).await?;
    if devices.is_empty() {
        // The server may just not show them.
        return Ok(());
    }
    let mut parts = Vec::new();
    let mut people = People::new();
    for user in all.people.keys() {
        if let Some(as_whom) = known_here(client, user).await? {
            people.insert(user.clone(), as_whom);
        }
    }
    for people in in_parts(people) {
        parts.push(Known {
            people,
            said: Some(crate::clock::heard_at()),
            ..Known::default()
        });
    }
    let mut different = those_who_are_different(client).await;
    different.retain(|user, _| all.people.contains_key(user));
    for different in in_parts(different) {
        parts.push(Known {
            different,
            ..Known::default()
        });
    }
    if all.lists.is_some() {
        parts.extend(lists(client).await?);
    }
    let (mut later, mut told) = (BTreeSet::new(), Vec::new());
    for id in all.groups.keys() {
        let room = client.get_room(id);
        let Some(room) = room.filter(|room| room.state() == RoomState::Joined) else {
            continue;
        };
        match let_in::known(&room, false).await {
            Ok((group, now)) => {
                parts.extend(about(id, group));
                told.push((room, now));
            }
            Err(error) => {
                tracing::info!("The other devices hear later who belongs in a group: {error}");
                later.insert(id.clone());
            }
        }
    }
    if let Some(only) = &all.only {
        devices.retain(|device| only.contains(device.device_id()));
    }
    let mut missed = BTreeSet::new();
    if !devices.is_empty() {
        for known in parts {
            missed.extend(send(client, devices.iter().collect(), &known).await?);
        }
    }
    // If only some were asked this time, the others may not know the newest of it.
    if missed.is_empty() && all.only.is_none() && !devices.is_empty() {
        for (room, told) in told {
            let_in::was_told(&room, told).await?;
        }
    }
    change_unheard(client, |now| {
        if missed.is_empty() && all.only.is_some() {
            // The others may not know the newest of it.
            now.only = None;
        } else if missed.is_empty() {
            now.people
                .retain(|user, at| all.people.get(user) != Some(at));
            now.groups
                .retain(|room, at| later.contains(room) || all.groups.get(room) != Some(at));
            now.lists = now.lists.filter(|at| all.lists != Some(*at));
        } else if *now == all && later.is_empty() {
            now.only = Some(missed);
        }
    })
    .await
    .map(drop)
}

/// As whom another device of this user knows people.
pub(crate) async fn load(client: &Client) -> Result<Who> {
    let told = told(client).await?.into_iter();
    let best = told.filter_map(|(user, words)| Some((user, words.best()?.name.clone())));
    Ok(best.collect())
}

/// Only what counts more than what this device knows itself.
async fn told(client: &Client) -> Result<Told> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

static TOLD_TURN: Mutex<()> = Mutex::const_new(());

async fn change_told(client: &Client, change: impl FnOnce(&mut Told)) -> Result<()> {
    let _turn = TOLD_TURN.lock().await;
    let mut all = told(client).await?;
    let before = all.clone();
    change(&mut all);
    if all != before {
        let all = serde_json::to_vec(&all)?;
        client.state_store().set_custom_value(KEY, all).await?;
    }
    Ok(())
}

/// More people than anybody knows, for each device. The one that says it can be the one that is about to be removed,
/// and this is read whenever something is sent.
const MOST_PEOPLE: usize = 10_000;
/// Of so many devices it's known what they say about somebody.
const MOST_WORDS: usize = 50;
/// And so many of each.
const MOST_OF_ONE: usize = 8;

/// The device with the ID `by` says this, and `said` is when.
fn take_in_people(all: &mut Told, by: &str, said: u64, more: People, now: u64) {
    all.retain(|_, words| {
        words.0.retain(|_, all| {
            all.retain(|word| !word.whom.is_never(now));
            !all.is_empty()
        });
        !words.0.is_empty()
    });
    // One that names thousands who aren't there doesn't keep out what the others say.
    let of_this = all.values().filter(|words| words.0.contains_key(by));
    let mut of_this = of_this.count();
    for (user, known) in more {
        if known.is_never(now) {
            continue;
        }
        let is_short = known.earlier.len() <= 10
            && known.through.len() <= 50
            && std::iter::once(&known.name)
                .chain(&known.earlier)
                .chain(known.through.iter().map(|(by, _)| by))
                .all(|name| name.len() <= 100);
        let is_new = !all.get(&user).is_some_and(|words| words.0.contains_key(by));
        if !is_short || is_new && of_this >= MOST_PEOPLE {
            continue;
        }
        of_this += usize::from(is_new);
        let words = &mut all.entry(user).or_default().0;
        if !words.contains_key(by) && words.len() >= MOST_WORDS {
            let oldest = words
                .iter()
                .min_by_key(|(_, all)| all.last().map(|word| word.at));
            let oldest = oldest.map(|(by, _)| by.clone());
            oldest.and_then(|oldest| words.remove(&oldest));
        }
        let all = words.entry(by.to_owned()).or_default();
        if let Some(before) = all.last_mut() {
            if before.whom == known {
                before.said = before.said.max(said);
                continue;
            }
            // It can know less than before too, if that came from a device that was removed. The server
            // can bring what it said earlier after that.
            if said < before.said {
                continue;
            }
            // Whoever has it now could fill this up within minutes.
            if all.len() >= MOST_OF_ONE {
                let is_new = all.last().is_some_and(|last| now.abs_diff(last.at) < DAY);
                match is_new {
                    true => drop(all.pop()),
                    false => drop(all.remove(1)),
                }
            }
        }
        let word = Word {
            at: now,
            said,
            whom: known,
        };
        all.push(word);
    }
}

/// These devices of the user were removed, each at its time by the server's clock. What they have said since then
/// doesn't count, nor what the others have from them. The others hear what this one knows without that.
pub(crate) async fn doubt(client: &Client, out: &BTreeMap<String, u64>) -> Result<()> {
    let _turn = COMPARES.lock().await;
    let mut who = BTreeSet::new();
    change_told(client, |all| who = forget(all, out)).await?;
    for user in &who {
        note_about(client, user).await?;
    }
    // First what they said before. If the app is closed here, that is known already.
    compare_now(client, &Vec::from_iter(who.clone())).await?;
    let more = client.encryption().doubt_told(out).await;
    who.extend(more.map_err(internal)?);
    if who.is_empty() {
        return Ok(());
    }
    tracing::info!("A removed device had said who {} people are", who.len());
    compare_now(client, &Vec::from_iter(who.clone())).await?;
    for user in &who {
        note_about(client, user).await?;
    }
    Ok(())
}

/// What they said until then stays. Returns about whom that changed anything.
fn forget(all: &mut Told, out: &BTreeMap<String, u64>) -> BTreeSet<OwnedUserId> {
    let mut who = BTreeSet::new();
    all.retain(|user, words| {
        let count = |words: &Words| words.0.values().map(Vec::len).sum::<usize>();
        let before = count(words);
        words.0.retain(|by, all| {
            all.retain(|word| !is_from(by, word, out));
            !all.is_empty()
        });
        if count(words) != before {
            who.insert(user.clone());
        }
        !words.0.is_empty()
    });
    who
}

/// Whether one of these said it, or said it to the one that did, after it was in other hands.
fn is_from(by: &str, word: &Word, out: &BTreeMap<String, u64>) -> bool {
    let through = word.whom.through.iter().map(|(by, at)| (&**by, *at));
    let mut from = std::iter::once((by, word.at)).chain(through);
    from.any(|(by, at)| out.get(by).is_some_and(|since| at >= *since))
}

/// This device can have seen somebody else first where another one knows better. From then on that's
/// somebody new, whom the user hasn't accepted. To be called when either comes: what the other one knows, or
/// what the server shows.
pub(crate) async fn compare(client: &Client, people: &[OwnedUserId]) -> Result<()> {
    let _turn = COMPARES.lock().await;
    compare_now(client, people).await
}

/// From reading what the other devices said until the last of it is taken in. Otherwise what a removed one had said
/// would be back right after it was taken out, and the server chooses the moment.
static COMPARES: Mutex<()> = Mutex::const_new(());

async fn compare_now(client: &Client, people: &[OwnedUserId]) -> Result<()> {
    let told = told(client).await?;
    let (mut known, mut known_better) = (Vec::new(), Vec::new());
    for user in people {
        let Some(words) = told.get(user) else {
            continue;
        };
        let encryption = client.encryption();
        let mut is_known = false;
        for (by, all) in &words.0 {
            let Some(word) = all.last() else { continue };
            let one = &word.whom;
            let answer = encryption.know_as(
                user,
                &one.name,
                one.by_user,
                one.since,
                one.checked,
                &one.earlier,
                by,
                &one.through,
                word.at,
            );
            match answer.await? {
                KnownAs::KnownBetterHere => {
                    tracing::warn!(
                        "The server may have shown another device somebody else for {user}"
                    );
                    known_better.push((user, by, word));
                    continue;
                }
                KnownAs::SomebodyElseIsShown => {
                    tracing::warn!("The server showed this device somebody else for {user}");
                }
                KnownAs::TheSame | KnownAs::NobodyYet => (),
            }
            is_known = true;
        }
        if is_known {
            known.push(user.clone());
        }
    }
    change_told(client, |all| {
        for (user, by, word) in known_better {
            if let Some(words) = all.get_mut(user)
                && words.0.get(by).and_then(|all| all.last()) == Some(word)
            {
                words.0.remove(by);
            }
        }
        all.retain(|_, words| !words.0.is_empty());
    })
    .await?;
    let_in::unlearn(client, &known).await
}

/// What the page has to hear about.
#[derive(Default)]
struct News {
    people: Vec<OwnedUserId>,
    gone: bool,
}

async fn hear(active: &Active, message: ToDeviceMessage) -> Result<News> {
    let client = &active.client;
    let Some(by) = trust::own_device_of(client, &message).await else {
        tracing::warn!("Somebody else says what this user knows");
        return Ok(News::default());
    };
    it_speaks(client, &devices::mark(&by)).await?;
    let Some(known) = message.raw.get_field::<Known>("content")? else {
        return Ok(News::default());
    };
    let mut news = News::default();
    let mut known = known;
    // First: nobody says it a second time.
    let different = std::mem::take(&mut known.different);
    let different = trust::hear_who_is_different(client, different).await;
    let different = different.unwrap_or_else(|error| {
        // It counts here all the same, until it can be written down. The rest is as important.
        tracing::error!("It isn't noted what another device said of a comparison: {error}");
        Vec::new()
    });
    // Until the words are taken in, or this device could be removed meanwhile, and nobody would take them out again.
    let turn = COMPARES.lock().await;
    let user = client.user_id().expect("signed in");
    if devices::is_out(client, user, by.device_id()).await {
        return Ok(news);
    }
    if known.people.values().any(|one| !one.through.is_empty()) {
        // The one that says it may not have heard yet that one of them was removed. And what it has from
        // here alone is nothing new.
        let all_out = devices::out_there(client).await?;
        let own = client.device_id().map(ToString::to_string);
        known.people.retain(|_, one| {
            one.through.iter().all(|(by, at)| {
                Some(by) != own.as_ref() && all_out.get(by).is_none_or(|since| at < since)
            })
        });
    }
    let people: Vec<_> = known.people.keys().cloned().collect();
    if !people.is_empty() {
        let (from, said) = (by.device_id().as_str(), known.said.unwrap_or_default());
        let there = crate::clock::heard_at();
        // A clock that was ahead once would keep everything else from there out until then.
        let said = said.min(there);
        let change = |all: &mut Told| take_in_people(all, from, said, known.people, there);
        change_told(client, change).await?;
        compare_now(client, &people).await?;
    }
    drop(turn);
    let by_whom = devices::mark(&by);
    let mut out = known.out;
    // Whoever has it could say that it's out only since now. No device says that about itself.
    out.remove(by.device_id());
    if !out.is_empty() {
        let here = &known.out_here;
        devices::are_out(active, &by_whom, out, known.out_since, here).await?;
    }
    if let Some(name) = &known.distrusted {
        devices::distrust_key(client, name).await?;
    }
    if !known.devices.is_empty() {
        devices::heard(active, by_whom.clone(), known.devices).await?;
    }
    if !known.vouched.is_empty() {
        devices::are_vouched_for(active, &by_whom, known.vouched).await?;
    }
    if !known.blocked.is_empty() || !known.blocked_heard.is_empty() {
        blocked::hear(active, &by_whom, &known.blocked, &known.blocked_heard).await?;
    }
    if !known.aside.is_empty() || !known.aside_heard.is_empty() {
        aside::hear(active, &by_whom, &known.aside, &known.aside_heard).await?;
    }
    for (room, with) in known.with {
        rooms::hear_with(client, &room, &with).await?;
    }
    for (room, group) in known.groups {
        let is_news = let_in::hear(client, &room, group, &by_whom).await?;
        // Somebody may not be a stranger any more. Not without news: two devices would tell each other without end.
        if is_news && let Some(changed) = active.people_changed.get() {
            let _ = changed.send(room);
        }
    }
    for (room, said) in known.timers {
        timer::hear(client, &room, said).await?;
    }
    if let Some(Receipts { on, at }) = known.receipts {
        aside::hear_receipts(active, &by_whom, on, at).await?;
    }
    // Also of those that aren't here: the server could show one a little later.
    if !known.gone.is_empty() {
        active.note_what_is_gone(&by_whom, known.gone).await?;
        news.gone = true;
    }
    if !known.declined.is_empty() {
        active
            .note_what_is_declined(&by_whom, known.declined)
            .await?;
        news.gone = true;
    }
    if let Some(cache) = client.event_cache() {
        // Only the newest are kept. With times from days to come a few hundred made-up ones would push out all others.
        let latest = MilliSecondsSinceUnixEpoch(UInt::new_saturating(crate::clock::words_until()));
        for (room, mut deletions) in known.deletions {
            deletions
                .iter_mut()
                .for_each(|one| one.at = one.at.min(latest));
            let Some(room) = client.get_room(&room) else {
                keep_for_later(client, room, deletions).await?;
                continue;
            };
            let heard = cache.hear_of_deletions(&room, deletions).await;
            heard.map_err(internal)?;
        }
    }
    if let Some(round) = known.round {
        let last = (known.parts, known.since);
        note_part(client, &devices::mark(&by), round, last).await?;
        if known.parts.is_some() {
            crate::senders::ask_again(client, &devices::mark(&by)).await?;
        }
    }
    news.people = people;
    news.people.extend(different);
    Ok(news)
}

type Early = BTreeMap<OwnedRoomId, Vec<Deletion>>;

/// Of chats that aren't here yet. The list of them can come after what another device says.
async fn keep_for_later(
    client: &Client,
    room: OwnedRoomId,
    deletions: Vec<Deletion>,
) -> Result<()> {
    let _turn = EARLY_TURN.lock().await;
    let store = client.state_store();
    let early = store.get_custom_value(EARLY).await?;
    let early = early.and_then(|early| serde_json::from_slice::<Early>(&early).ok());
    let mut early = early.unwrap_or_default();
    early.entry(room).or_default().extend(deletions);
    make_room(&mut early, MOST_EARLY);
    store
        .set_custom_value(EARLY, serde_json::to_vec(&early)?)
        .await?;
    Ok(())
}

/// The oldest go, of whoever has the most of them in one chat. So nobody pushes out what others deleted.
fn make_room(early: &mut Early, most: usize) {
    let mut of: BTreeMap<(OwnedRoomId, OwnedUserId), Vec<_>> = BTreeMap::new();
    for (room, all) in &*early {
        for one in all {
            let of = of.entry((room.clone(), one.by.clone())).or_default();
            of.push((one.at, one.redaction.clone()));
        }
    }
    let all: usize = of.values().map(Vec::len).sum();
    if all <= most {
        return;
    }
    tracing::warn!("Another device knows of too many deleted messages in chats that aren't here");
    // So many of each stay that all of them fit.
    let (mut each, mut too_many) = (0, most + 1);
    while each < too_many {
        let next = (each + too_many).div_ceil(2);
        if of.values().map(|of| of.len().min(next)).sum::<usize>() <= most {
            each = next;
        } else {
            too_many = next - 1;
        }
    }
    let gone: BTreeSet<_> = of
        .into_iter()
        .flat_map(|((room, _), mut of)| {
            of.sort_unstable();
            of.truncate(of.len().saturating_sub(each));
            of.into_iter().map(move |(_, one)| (room.clone(), one))
        })
        .collect();
    for (room, all) in &mut *early {
        all.retain(|one| !gone.contains(&(room.clone(), one.redaction.clone())));
    }
    early.retain(|_, all| !all.is_empty());
}

async fn hear_early_deletions(client: &Client) -> Result<()> {
    let _turn = EARLY_TURN.lock().await;
    let store = client.state_store();
    let early = store.get_custom_value(EARLY).await?;
    let early = early.and_then(|early| serde_json::from_slice::<Early>(&early).ok());
    let (Some(mut early), Some(cache)) = (early, client.event_cache()) else {
        return Ok(());
    };
    let here: Vec<_> = early
        .keys()
        .filter_map(|room| client.get_room(room))
        .collect();
    if here.is_empty() {
        return Ok(());
    }
    for room in here {
        let deletions = early.remove(room.room_id()).unwrap_or_default();
        let heard = cache.hear_of_deletions(&room, deletions).await;
        heard.map_err(internal)?;
    }
    if early.is_empty() {
        store.remove_custom_value(EARLY).await?;
    } else {
        store
            .set_custom_value(EARLY, serde_json::to_vec(&early)?)
            .await?;
    }
    Ok(())
}

impl Engine {
    pub(crate) fn hear_what_is_known(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let kinds = vec![KIND.into(), ASK.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        // An answer is everything that this device knows, and can take minutes on a slow line. Whatever the others
        // say meanwhile would only be in memory, and for them it's told.
        let (to_answer, mut questions) = tokio::sync::mpsc::channel(QUESTIONS);
        let asked = account.clone();
        active.spawn(async move {
            while let Some(question) = questions.recv().await {
                let Some(active) = asked.upgrade() else {
                    return;
                };
                if let Err(error) = answer(&active.client, &question).await {
                    tracing::warn!("Didn't tell another device what it missed: {error}");
                }
            }
        });
        // The server gives each of them once. What waits behind others is lost if the app is closed meanwhile, and that
        // somebody may be in between isn't said again.
        let (first, at_once) = (engine.clone(), account.clone());
        let warnings = active
            .client
            .subscribe_to_custom_to_device_messages(vec![KIND.into()]);
        active.spawn(async move {
            let mut warnings = pin!(warnings);
            while let Some(message) = warnings.next().await {
                let Some(active) = at_once.upgrade() else {
                    return;
                };
                let content = message.raw.get_field::<Known>("content").ok().flatten();
                let different = content.map(|known| known.different).unwrap_or_default();
                if different.is_empty()
                    || trust::own_device_of(&active.client, &message)
                        .await
                        .is_none()
                {
                    continue;
                }
                match trust::hear_who_is_different(&active.client, different).await {
                    Ok(people) if !people.is_empty() => {
                        first.emit("trust.identities", json!({ "people": people }));
                    }
                    Ok(_) => (),
                    Err(error) => tracing::error!("It isn't noted who was different: {error}"),
                }
            }
        });
        active.spawn(async move {
            let mut messages = pin!(messages);
            while let Some(message) = messages.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let kind = message.raw.get_field::<String>("type").ok().flatten();
                if kind.as_deref() == Some(ASK) {
                    if to_answer.try_send(message).is_err() {
                        tracing::warn!("Too many questions at once. They ask again");
                    }
                    continue;
                }
                let mut heard = hear(&active, message.clone()).await;
                // Nobody says it again.
                for wait in [1, 5] {
                    if heard.is_ok() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    heard = hear(&active, message.clone()).await;
                }
                match heard {
                    Ok(news) => {
                        if !news.people.is_empty() {
                            engine.emit("trust.identities", json!({ "people": news.people }));
                        }
                        if news.gone {
                            active.look_gone.notify_one();
                        }
                    }
                    Err(error) => {
                        tracing::warn!("Didn't note what another device knows: {error}");
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::UserId;

    use super::*;

    #[test]
    fn nobody_pushes_out_what_somebody_else_deleted() {
        let one = |by: &str, n: u32| -> Deletion {
            let event = format!("${by}{n}");
            serde_json::from_value(json!({
                "event": event, "redaction": format!("{event}r"), "by": format!("@{by}:x"),
                "reason": "", "at": 1000 + n,
            }))
            .unwrap()
        };
        let room: OwnedRoomId = "!a:x".try_into().unwrap();
        let mut early = Early::new();
        let all = early.entry(room.clone()).or_default();
        all.extend((0..3).map(|n| one("ann", n)));
        all.extend((10..60).map(|n| one("spam", n)));
        make_room(&mut early, 53);
        assert_eq!(early[&room].len(), 53);
        make_room(&mut early, 20);
        let left = &early[&room];
        let of = |by: &str| left.iter().filter(|one| one.by == by).collect::<Vec<_>>();
        assert_eq!((of("@ann:x").len(), of("@spam:x").len()), (3, 17));
        // The newest of them.
        assert!(
            of("@spam:x")
                .iter()
                .all(|one| u64::from(one.at.get()) > 1042)
        );
        make_room(&mut early, 0);
        assert!(early.is_empty());
    }

    /// The device that says so can be in the wrong hands.
    #[test]
    fn another_device_cant_fill_this_one_with_people() {
        let as_whom = |name: &str, earlier: usize| AsWhom {
            name: name.to_owned(),
            by_user: false,
            since: 1,
            checked: false,
            earlier: vec!["before".to_owned(); earlier],
            through: vec![],
        };
        let user = |one: usize| UserId::parse(format!("@somebody{one}:x")).unwrap();
        let mut all = Told::new();
        let odd = [
            (user(1), as_whom(&"x".repeat(101), 0)),
            (user(2), as_whom("Ben", 11)),
        ];
        take_in_people(&mut all, "PHONE", 1, odd.into(), 10);
        assert!(all.is_empty());
        let many = (0..MOST_PEOPLE + 5).map(|one| (user(one), as_whom("Ben", 10)));
        take_in_people(&mut all, "PHONE", 1, many.collect(), 10);
        assert_eq!(all.len(), MOST_PEOPLE);
        for device in 0..MOST_WORDS + 5 {
            let one = [(user(1), as_whom("Ben", 0))];
            take_in_people(&mut all, &format!("D{device}"), 1, one.into(), 10);
        }
        assert_eq!(all[&user(1)].0.len(), MOST_WORDS);
        // Nor does that keep out whom another one names.
        let one = [(user(MOST_PEOPLE + 9), as_whom("Carol", 0))];
        take_in_people(&mut all, "LAPTOP", 1, one.into(), 10);
        assert!(all.contains_key(&user(MOST_PEOPLE + 9)));
    }

    #[test]
    fn a_second_absence_is_asked_about_too() {
        let asked = |asked: &[&str]| asked.iter().map(ToString::to_string).collect();
        let mut first = ToAsk::anew(None, 10 * DAY, 50 * DAY);
        assert!(first.waits_for_somebody(51 * DAY));
        assert!(!first.waits_for_somebody(58 * DAY));
        (first.asked, first.tries) = (asked(&["phone"]), 7);
        let second = ToAsk::anew(Some(first), 52 * DAY, 90 * DAY);
        assert_eq!((second.since, second.tries), (10 * DAY, 0));
        assert!(second.asked.is_empty(), "the phone's answer may be gone");
        assert!(second.waits_for_somebody(91 * DAY));
    }

    #[test]
    fn an_answer_that_is_cut_short_is_asked_for_again() {
        let at = |time: u64| Moment::of(time * DAY);
        let both = || ["phone".to_owned(), "tablet".to_owned()].into_iter();
        let mut to_ask = ToAsk::anew(None, 10 * DAY, 50 * DAY);
        to_ask.ask_again(at(50));
        assert_eq!(to_ask.again, 0, "nobody was asked yet");
        (to_ask.asked, to_ask.at) = (both().collect(), Some(at(50)));
        assert!(!to_ask.is_through(both()));
        // Two of three parts from the one, and all from the other, whose first ones say less far back.
        let last = (Some(3), Some(9 * DAY));
        assert!(to_ask.read_a_part("phone", 1, (None, None)));
        assert!(to_ask.read_a_part("phone", 1, last));
        for (round, since) in [(1, 11 * DAY), (2, 10 * DAY)] {
            assert!(!to_ask.heard.contains("tablet"));
            assert!(to_ask.read_a_part("tablet", round, (None, None)));
            assert!(to_ask.read_a_part("tablet", round, (Some(2), Some(since))));
        }
        assert!(to_ask.heard.contains("tablet") && !to_ask.is_through(both()));
        to_ask.ask_again(at(50));
        assert!(to_ask.asked.contains("phone"), "it can still be answering");
        to_ask.ask_again(at(51));
        assert!(!to_ask.asked.contains("phone") && to_ask.asked.contains("tablet"));
        // The rest of the round is enough, if it comes after all.
        assert!(to_ask.read_a_part("phone", 1, last));
        assert!(to_ask.is_through(both()));
        // One that never answers isn't asked for ever.
        let mut to_ask = ToAsk::anew(None, 10 * DAY, 50 * DAY);
        let asks = (50 * 24..150 * 24).filter(|hour| {
            let now = Moment::of(hour * DAY / 24);
            let before = to_ask.again;
            (to_ask.asked, to_ask.at) = (both().collect(), to_ask.at.or(Some(now)));
            to_ask.ask_again(now);
            let asks = to_ask.again > before;
            to_ask.at = if asks { Some(now) } else { to_ask.at };
            asks
        });
        assert_eq!(asks.count(), usize::from(ONCE_MORE));
        // But once it says anything, weeks later.
        assert!(!to_ask.is_through(both()) && !to_ask.sleeps());
        to_ask.tries = 1;
        let day = |days| Moment::of(days * DAY);
        assert!(to_ask.sleeps() && !to_ask.it_speaks("phone", to_ask.at.unwrap()));
        assert!(to_ask.it_speaks("phone", day(200)));
        assert!(!to_ask.asked.contains("phone") && to_ask.asked.contains("tablet"));
        assert!(!to_ask.sleeps());
        (to_ask.asked, to_ask.tries, to_ask.at) = (both().collect(), 1, Some(day(200)));
        assert!(!to_ask.it_speaks("phone", day(200)), "its answer is coming");
        to_ask.asked.remove("phone");
        assert!(to_ask.it_speaks("phone", day(202)), "it was never reached");
        for round in 0..200 {
            to_ask.read_a_part("phone", round, (None, None));
        }
        assert!(to_ask.read.len() <= 100);
        // If none was ever reached, it goes on later.
        let mut to_ask = ToAsk::anew(None, 10 * DAY, 50 * DAY);
        (to_ask.tries, to_ask.at) = (ASKS, Some(at(50)));
        to_ask.ask_again(at(51));
        assert_eq!((to_ask.tries, to_ask.again), (0, 1));
    }

    /// In a message that is about something else there isn't room for all of them.
    #[test]
    fn the_most_important_ones_come_first_where_little_fits() {
        let id = |name: String| OwnedDeviceId::from(name.as_str());
        let mut out: super::Out = (0..400)
            .map(|one| (id(format!("{one:0>100}")), 1_000 + one))
            .collect();
        out.extend([(id("HERE".into()), 1), (id("HADIT".into()), 2)]);
        let here = BTreeSet::from([id("HERE".into())]);
        let first = BTreeSet::from(["HADIT".to_owned()]);
        let short = super::in_short(out, &here, &first);
        assert!(short.contains_key(&id("HERE".into())) && short.contains_key(&id("HADIT".into())));
        assert!(short.contains_key(&id(format!("{:0>100}", 399))));
        assert!(short.len() < 45, "{}", short.len());
        let few = super::Out::from([(id("ONE".into()), 7)]);
        assert_eq!(super::in_short(few.clone(), &here, &first), few);
    }

    #[test]
    fn who_was_removed_is_said_more_than_once() {
        let (mut said, mut now) = (Said::anew(), 100 * DAY);
        let mut times = Vec::new();
        while said.is_due("phone", now) {
            assert!(times.len() < 10);
            said.was_said("phone", now);
            assert!(said.was_heard("phone"));
            // One that is never reached keeps nobody else from hearing it.
            assert!(said.is_due("tablet", now) && !said.was_heard("tablet"));
            times.push(now);
            let (_, next) = said.to["phone"];
            assert!(!said.is_due("phone", next - 1) || times.len() > 3);
            assert!(said.is_due("phone", now.saturating_sub(3 * DAY)) || times.len() > 3);
            now = next;
        }
        let minute = 60 * 1000;
        let after = [0, minute / 2, minute * 21 / 2, minute * 21 / 2 + DAY];
        assert_eq!(times, after.map(|time| 100 * DAY + time));
    }

    #[test]
    fn who_was_removed_is_said_again_to_those_who_are_there() {
        let mut said = Said::anew();
        let next = |said: &Said, marks: &[&str], now| {
            let marks = marks.iter().map(|mark| (*mark).to_owned());
            said.next(marks, now).map(|next| next.as_secs())
        };
        assert_eq!(next(&said, &["phone"], DAY), None);
        said.was_said("phone", DAY);
        assert_eq!(next(&said, &["phone", "tablet"], DAY + 1000), Some(29));
        // It signed itself out, and the other one never heard it.
        assert_eq!(next(&said, &["tablet"], DAY + 1000), None);
        // It was to hear it just now, and couldn't be reached. The growing pause is for that.
        assert_eq!(next(&said, &["phone"], DAY + 60_000), None);
    }

    #[test]
    fn a_new_device_goes_on_asking_for_a_month() {
        let mut new = New {
            since: 0,
            at: None,
            asked: 0,
            read: BTreeMap::new(),
            has_others: true,
            others: BTreeSet::new(),
            told: false,
        };
        let mut asked = Vec::new();
        for minute in 0..31 * 24 * 60 {
            new.told |= new.is_strange(minute * 60_000, 1);
            let waits = minute * 60_000;
            if new.is_over(waits, 1, false) {
                break;
            }
            if waits > new.next() {
                asked.push(minute);
                new.asked += 1;
            }
        }
        assert_eq!(asked[..5], [3, 5, 7, 9, 24 * 60 + 1]);
        assert_eq!(asked.len(), 4 + 29);
        assert!(new.is_over(31 * DAY, 1, true));
        // Nobody is there who could say anything, because the user removed them, or the server hides them.
        assert!(new.is_over(0, 0, true));
        assert!(!new.is_over(6 * DAY, 0, false));
        assert!(new.is_over(8 * DAY, 0, false));
        new.told = false;
        assert!(!new.is_over(800 * DAY, 0, false) && !new.is_over(800 * DAY, 1, false));
        // The first one of an account, or one that the server showed as such.
        new.has_others = false;
        assert!(new.is_over(0, 1, false));
        new.asked = 3;
        assert!(!new.is_over(6 * DAY, 1, false));
    }

    #[test]
    fn the_user_hears_that_nobody_says_anything() {
        let new = |asked, has_others, told| New {
            since: 0,
            at: None,
            asked,
            read: BTreeMap::new(),
            has_others,
            others: BTreeSet::new(),
            told,
        };
        let (soon, late) = (9 * 60_000, 11 * 60_000);
        assert!(new(4, true, false).is_strange(late, 1));
        assert!(!new(4, true, false).is_strange(soon, 1));
        // The app was closed meanwhile, and nobody was asked yet.
        assert!(!new(0, true, false).is_strange(DAY, 1));
        // The server doesn't show them any more.
        assert!(new(0, true, false).is_strange(late, 0));
        assert!(!new(4, true, true).is_strange(late, 1));
        assert!(!new(3, false, false).is_strange(late, 1));
    }

    #[test]
    fn many_questions_at_once_get_one_answer() {
        let whom = (None, "a device of this test".to_owned());
        assert!(!was_just_answered(&whom, 5));
        let now = Instant::now();
        let answers = |since, at: Instant, often| {
            let one = Answered {
                since,
                at,
                began: at,
                often,
            };
            answered().lock().unwrap().insert(whom.clone(), one);
        };
        answers(5, now, 1);
        assert!(was_just_answered(&whom, 5) && was_just_answered(&whom, 9));
        assert!(!was_just_answered(&whom, 4), "that's further back");
        let before = now.checked_sub(Duration::from_secs(100)).unwrap();
        answers(5, before, 1);
        assert!(!was_just_answered(&whom, 5));
        // Each time a little further back, to get everything again and again.
        answers(5, before, ANSWERS);
        assert!(was_just_answered(&whom, 4));
        let last = answered().lock().unwrap().remove(&whom);
        assert_eq!(Answered::once_more(last, 3).often, ANSWERS + 1);
        assert_eq!(Answered::once_more(None, 3).often, 1);
    }

    /// Whoever has a device that the user approved says for it that the user had decided at the end of all times.
    #[test]
    fn nobody_decides_for_ever() {
        let bob = UserId::parse("@bob:localhost").unwrap();
        let now = 1_800_000_000_000;
        let known = |name: &str, since| {
            let one = AsWhom {
                name: name.to_owned(),
                by_user: true,
                since,
                checked: true,
                earlier: vec![],
                through: vec![],
            };
            People::from([(bob.clone(), one)])
        };
        let before = json!({ "@bob:localhost": ["false", true, u64::MAX, true] });
        let mut all: Told = serde_json::from_value(before).unwrap();
        assert_eq!(all[&bob].best().unwrap().name, "false");
        take_in_people(&mut all, "PHONE", 1, known("real", now), now);
        assert_eq!(all[&bob].best().unwrap().name, "real");
        take_in_people(&mut all, "THIEF", 1, known("false", u64::MAX), now);
        assert_eq!(all[&bob].best().unwrap().name, "real");
    }

    #[test]
    fn a_new_device_doesnt_know_better() {
        let bob = UserId::parse("@bob:localhost").unwrap();
        let known = |name: &str, by_user, since| {
            let name = name.to_owned();
            let one = AsWhom {
                name,
                by_user,
                since,
                checked: false,
                earlier: vec![],
                through: vec![],
            };
            People::from([(bob.clone(), one)])
        };
        let (mut all, mut number) = (Told::new(), 0);
        let mut hears = |more: People| {
            number += 1;
            take_in_people(&mut all, &format!("D{number}"), 1, more, 5000);
            all[&bob].best().unwrap().name.clone()
        };
        assert_eq!(hears(known("real", false, 1000)), "real");
        assert_eq!(hears(known("false", false, 2000)), "real");
        assert_eq!(hears(known("first", false, 500)), "first");
        // He started over, and the user went on with that.
        assert_eq!(hears(known("new", true, 3000)), "new");
        assert_eq!(hears(known("first", false, 500)), "new");
        assert_eq!(hears(known("before", true, 2500)), "new");
        assert_eq!(hears(known("newer", true, 4000)), "newer");
        // As it was written before.
        let old: People = serde_json::from_str(r#"{ "@bob:localhost": "old" }"#).unwrap();
        assert_eq!(hears(old), "newer");
    }

    /// What one of them said goes with it, and what the others said stays, also what they said before.
    #[test]
    fn what_a_removed_device_said_goes_with_it() {
        let bob = UserId::parse("@bob:localhost").unwrap();
        let known = |name: &str, since, through: &[(&str, u64)]| {
            let through = through.iter();
            let one = AsWhom {
                name: name.to_owned(),
                by_user: true,
                since,
                checked: false,
                earlier: vec![],
                through: through.map(|(by, at)| (by.to_string(), *at)).collect(),
            };
            People::from([(bob.clone(), one)])
        };
        let mut all = Told::new();
        take_in_people(&mut all, "PHONE", 5, known("real", 1000, &[]), 2000);
        take_in_people(&mut all, "THIEF", 1, known("false", 3000, &[]), 4000);
        let relayed = known("false", 3000, &[("THIEF", 3900)]);
        take_in_people(&mut all, "TABLET", 1, relayed, 9000);
        // The server brings an older word once more, and that changes nothing.
        take_in_people(&mut all, "PHONE", 4, known("first", 5000, &[]), 4002);
        let written = serde_json::to_string(&all).unwrap();
        all = serde_json::from_str(&written).unwrap();
        let best = |all: &Told| {
            all.get(&bob)
                .map(|words| words.best().unwrap().name.clone())
        };
        assert_eq!(best(&all).unwrap(), "false");
        let out = |id: &str, since| BTreeMap::from([(id.to_owned(), since)]);
        // It was the user's until then.
        assert!(forget(&mut all, &out("THIEF", 4002)).is_empty());
        assert!(forget(&mut all, &out("TABLET", 9001)).is_empty());
        assert_eq!(best(&all).unwrap(), "false");
        // And now it turns out that it wasn't.
        assert_eq!(forget(&mut all, &out("THIEF", 3500)).len(), 1);
        assert_eq!(
            (best(&all).unwrap().as_str(), all[&bob].0.len()),
            ("real", 1)
        );
        // The phone had it from somebody too, and says so now.
        take_in_people(&mut all, "PHONE", 6, known("first", 500, &[]), 5000);
        assert_eq!(best(&all).unwrap(), "first");
        // Somebody has the phone, and says as much as they like. The true word is still there.
        for number in 0..50 {
            let odd = known(&format!("odd {number}"), 6000 + number, &[]);
            take_in_people(&mut all, "PHONE", 7 + number, odd, 7000 + number);
        }
        assert_eq!(best(&all).unwrap(), "odd 49");
        forget(&mut all, &out("PHONE", 7000));
        assert_eq!(best(&all).unwrap(), "first");
    }

    #[test]
    fn what_is_known_goes_in_parts_and_all_of_it() {
        let all: BTreeMap<_, _> = (0..2 * AT_ONCE + 1).map(|one| (one, ())).collect();
        let parts = in_parts(all.clone());
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| part.len() <= AT_ONCE));
        assert_eq!(parts.into_iter().flatten().collect::<BTreeMap<_, _>>(), all);
        assert!(in_parts(BTreeMap::<u8, u8>::new()).is_empty());

        // About the longest that somebody's address and fingerprint get here.
        let people = (0..AT_ONCE).map(|number| {
            let user = format!("@somebody{number:050}:152-67-174-226.sslip.io");
            let known = AsWhom {
                name: "f".repeat(64),
                by_user: false,
                since: 1_798_724_629_844,
                checked: true,
                earlier: vec![],
                through: vec![],
            };
            (UserId::parse(user).unwrap(), known)
        });
        let known = Known {
            people: people.collect(),
            ..Known::default()
        };
        assert!(serde_json::to_string(&known).unwrap().len() < 45_000);
    }

    mod order {
        use crate::dice::Dice;
        use matrix_sdk::ruma::user_id;

        use super::super::{AsWhom, People, ToAsk, Told, take_in_people};

        /// Each device says it at a time of its own, and the server hands that out as it likes.
        #[test]
        fn as_whom_the_others_know_somebody_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0051);
            let bob = user_id!("@bob:x");
            for case in 0..3_000 {
                let some = 2 + dice.roll(10);
                let all: Vec<_> = (1..=some)
                    .map(|said| {
                        let whom = AsWhom {
                            name: dice.one_of(&["one", "two", "three"]).to_owned(),
                            by_user: dice.roll(2) == 0,
                            since: 1 + dice.roll(4),
                            checked: false,
                            earlier: Vec::new(),
                            through: Vec::new(),
                        };
                        (dice.one_of(&["PHONE", "TABLET", "PC"]), said, whom)
                    })
                    .collect();
                let mut hears = || {
                    let mut told = Told::new();
                    for (by, said, whom) in dice.shuffled(&all) {
                        let people = People::from([(bob.to_owned(), whom)]);
                        take_in_people(&mut told, by, said, people, 100);
                    }
                    let words = &told[bob];
                    // When it came first, and what was said before, hangs on what this device has heard.
                    let last = words.0.iter().map(|(by, all)| {
                        let last = all.last().expect("none is empty");
                        (by.clone(), last.said, last.whom.clone())
                    });
                    (last.collect::<Vec<_>>(), words.best().cloned())
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        /// Everything that another device says comes in parts, and the last one says how many there are.
        #[test]
        fn whether_all_parts_are_here_hangs_on_no_order() {
            for last_at in 0..4 {
                let mut to_ask = ToAsk::anew(None, 10, 50);
                for part in 0..4 {
                    let last = match part == last_at {
                        true => (Some(4), Some(9)),
                        false => (None, None),
                    };
                    to_ask.read_a_part("PHONE key", 1, last);
                }
                assert!(to_ask.heard.contains("PHONE key"), "{last_at}");
            }
        }
    }
}
