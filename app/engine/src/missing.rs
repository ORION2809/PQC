//! Messages that the server leaves out.
//!
//! It can't read what it passes on, but it could keep a message to itself, and nobody would notice. So
//! each message says inside the encryption which one its device sent before. If that one isn't here,
//! though everything around it is, the chat says that something is missing.
//!
//! There are honest reasons for a message not to be here. In each of those nothing is said: rather a
//! message that is missing without a word than a word about one that isn't missing.
//!
//! It could also pass one on hours later. “Yes” would then answer another question. So each message
//! says when it was written, too, and the chat shows that if the server gives another time, or puts it
//! behind something that was written much later. And if a message stands behind one that names it, the
//! chat shows that too: two answers that change places say something else.
//!
//! And somebody with an app of their own can have people see different words in the same place. Where
//! this device holds a sign of that, the chat says it.

use std::collections::{BTreeMap, BTreeSet};

use matrix_sdk::{
    Client, Room,
    deserialized_responses::{EncryptionInfo, TimelineEvent},
    ruma::{
        OwnedDeviceId, OwnedEventId, OwnedUserId, UserId,
        events::ignored_user_list::IgnoredUserListEventContent,
    },
};
use matrix_sdk_base::crypto::olm::{
    self, AFTER, NOT_THE_ONLY_ONE, PLACE, PLACES, WRITTEN, is_about, is_meant_for, is_one_of,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json, value::RawValue};

use crate::{
    Result,
    absence::Absence,
    clock::there,
    disappearing::{internal, is_deleted},
    let_in::OUT,
    names::{self, NewName},
};

/// About as many of the newest messages are looked at, or more if more of them are on the screen.
const NEWEST: usize = 500;
/// To look at them takes a while, and it's done again with each message.
const MOST: usize = 4000;
/// The server deletes messages after some time, and this device could have been away until then.
const LONGEST: u64 = 25 * DAY;
const DAY: u64 = 24 * 60 * 60 * 1000;

/// By a server that deletes earlier than most. One that says less than a week isn't believed: it could take away any
/// message then, and say that it was over.
fn longest(kept: u64) -> u64 {
    (kept.max(7 * DAY) - 2 * DAY).min(LONGEST)
}

/// More names than an app writes for one message. Whoever sends thousands would keep everybody's device busy
/// with looking for them.
const MOST_NAMES: usize = 16;

/// A message takes seconds, and clocks differ a little.
const LATE: u64 = 10 * 60 * 1000;

/// Until when somebody was blocked, in milliseconds since 1970. What they wrote until then isn't here.
type Blocked = BTreeMap<OwnedUserId, u64>;
const BLOCKED: &[u8] = b"nacre.missing.blocked";

async fn blocked(client: &Client) -> Result<Blocked> {
    let saved = client.state_store().get_custom_value(BLOCKED).await?;
    Ok(match saved {
        Some(saved) => serde_json::from_slice(&saved)?,
        None => Blocked::new(),
    })
}

/// To be called at the start, and when the list of blocked people changes.
pub(crate) async fn note_blocked(client: &Client) -> Result<()> {
    let list = client
        .account()
        .account_data::<IgnoredUserListEventContent>()
        .await?;
    let list = list.map(|list| list.deserialize()).transpose()?;
    let list = list.map(|list| list.ignored_users).unwrap_or_default();
    let before = blocked(client).await?;
    let mut now = before.clone();
    for (user, until) in &mut now {
        if *until == u64::MAX && !list.contains_key(user) {
            *until = there();
        }
    }
    now.extend(list.into_keys().map(|user| (user, u64::MAX)));
    if now != before {
        let now = serde_json::to_vec(&now)?;
        client.state_store().set_custom_value(BLOCKED, now).await?;
    }
    Ok(())
}

/// What counts of an event.
struct One {
    /// The device that sent it.
    from: Option<(OwnedUserId, Option<OwnedDeviceId>)>,
    sender: Option<OwnedUserId>,
    /// More than one if this device sent it more than once.
    places: Vec<String>,
    /// The message that its device sent before it. More than one name if that one went out more than
    /// once: nobody knows which of them the server passed on.
    after: Vec<String>,
    /// Nobody can say which message it was: it was deleted, or it can't be opened.
    is_blank: bool,
    at: u64,
    event: Option<OwnedEventId>,
    /// When its device sent it, by the server's clock.
    written: Option<u64>,
    /// It's a change of this one, and has no place of its own in the chat.
    changes: Option<OwnedEventId>,
    /// The user was out of the chat from then on. The chat says it there.
    is_out: bool,
}

fn read<T: DeserializeOwned>(event: &TimelineEvent, name: &str) -> Option<T> {
    event.raw().get_field(name).ok().flatten()
}

/// One name, or several.
fn names(event: &TimelineEvent, name: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Names {
        One(String),
        Any(Vec<String>),
    }
    match read(event, name) {
        Some(Names::One(name)) => vec![name],
        Some(Names::Any(names)) if names.len() <= MOST_NAMES => names,
        _ => vec![],
    }
}

/// How an event belongs to another one, and to which.
fn related(event: &TimelineEvent) -> Option<(String, OwnedEventId)> {
    let content: Value = read(event, "content")?;
    let relation = &content["m.relates_to"];
    let id = relation["event_id"].as_str()?.try_into().ok()?;
    Some((relation["rel_type"].as_str()?.to_owned(), id))
}

/// Which message each of these changes, if its sender may: nobody's app says anything about the messages of others.
fn changed(events: &[TimelineEvent]) -> Vec<Option<OwnedEventId>> {
    let here: BTreeMap<_, _> = events
        .iter()
        .filter_map(|event| Some((event.event_id()?, event)))
        .collect();
    let of = |event: &TimelineEvent| {
        let sender = &event.encryption_info()?.sender;
        let (_, id) = related(event).filter(|(kind, _)| kind == "m.replace")?;
        let message = here.get(&*id)?;
        (message.encryption_info().map(|info| &info.sender) == Some(sender)
            && is_meant_for(event.raw(), message.raw()))
        .then_some(id)
    };
    events.iter().map(of).collect()
}

/// Messages and changes of which their sender made two with the same name.
fn twice(events: &[TimelineEvent], changed: &[Option<OwnedEventId>]) -> Vec<Twice> {
    let found = events.iter().zip(changed).filter_map(|(event, changes)| {
        let is_marked = read(event, NOT_THE_ONLY_ONE) == Some(true);
        // In the clear the server could write it beside anything.
        let is_marked = is_marked && event.encryption_info().is_some();
        let event = event.event_id().filter(|_| is_marked)?.to_owned();
        let changes = changes.clone();
        Some(Twice { event, changes })
    });
    found.collect()
}

/// Of which messages somebody had other words when they reacted, and who, by what their app says inside the
/// encryption: which message it was, by its name and by what was in it.
fn other_words(events: &[TimelineEvent]) -> Vec<(OtherWords, &EncryptionInfo)> {
    let here: BTreeMap<_, _> = events
        .iter()
        .filter(|event| event.encryption_info().is_some())
        .filter_map(|event| Some((event.event_id()?, event)))
        .collect();
    let found = events.iter().filter_map(|event| {
        let info = event.encryption_info()?;
        let by = info.sender.clone();
        let (kind, id) = related(event)?;
        let message = here.get(&*id).filter(|_| kind == "m.annotation")?;
        // With another name it's the server that gave it to this one.
        let is_it = olm::belongs_to(event.raw()).is_some_and(|names| {
            !olm::names_of(message.raw()).is_empty() && is_one_of(message.raw(), &names)
        });
        let answers = olm::answers(event.raw());
        (is_it && !is_deleted(message.raw()) && !is_about(&answers, message.raw()))
            .then_some((OtherWords { event: id, by }, &**info))
    });
    found.collect()
}

impl One {
    fn new(event: &TimelineEvent) -> Self {
        let names = |name| names(event, name);
        let info = event.encryption_info();
        // Inside the encryption, or the server could write it.
        let after = info.map(|_| names(AFTER)).unwrap_or_default();
        let places = info.map(|_| [names(PLACE), names(PLACES)].concat());
        let places = places.unwrap_or_default();
        // It shows as deleted if it was encrypted. The server could also put something empty there that
        // the chat doesn't show, and then nobody would hear of what is missing.
        let kind = read::<String>(event, "type");
        let was_encrypted = kind.as_deref() == Some("m.room.encrypted")
            && read::<serde_json::Value>(event, "state_key").is_none();
        let is_emptied = is_deleted(event.raw()) && (info.is_some() || was_encrypted);
        Self {
            from: info.map(|info| (info.sender.clone(), info.sender_device.clone())),
            sender: event.sender(),
            is_blank: event.kind.is_utd() || is_emptied && places.is_empty(),
            places,
            after,
            at: event.timestamp().map_or(0, |at| at.get().into()),
            event: event.event_id().map(ToOwned::to_owned),
            written: info.and_then(|_| read(event, WRITTEN)),
            changes: None,
            is_out: false,
        }
    }
}

/// What was written at another time than the server says, or long before something that stands above.
fn late(all: &[One]) -> Vec<Late> {
    // What was written last so far, going by those whose times agree.
    let mut newest = 0;
    let mut found = Vec::new();
    for one in all {
        let Some(written) = one.written else { continue };
        let disagrees = written.abs_diff(one.at) > LATE;
        if disagrees || written.saturating_add(LATE) < newest {
            found.extend(one.event.clone().map(|event| Late {
                event,
                written,
                disagrees,
                changes: one.changes.clone(),
            }));
        } else {
            // By the time that the sender gives alone, one message could make those after it look late.
            newest = newest.max(written.min(one.at));
        }
    }
    found
}

/// What stands behind a message that its device sent after it.
fn moved(all: &[One]) -> Vec<OwnedEventId> {
    let mut named = BTreeSet::new();
    let mut found = Vec::new();
    for one in all {
        // Nobody else can say it.
        let is_named = |place| named.contains(&(&one.from, place));
        if one.places.iter().any(is_named) {
            found.extend(one.event.clone());
        }
        named.extend(one.after.iter().map(|name| (&one.from, name)));
    }
    found
}

/// Which of these messages, given by their position, come after one that isn't among them. Whether it
/// was here earlier is still to be asked.
fn suspicious(
    all: &[One],
    blocked: &Blocked,
    away: &[Absence],
    now: u64,
    longest: u64,
) -> Vec<usize> {
    // Only what somebody sent from there: who got a message knows its name, and could hide from others
    // that it's missing.
    let here: BTreeSet<_> = all
        .iter()
        .filter_map(|one| Some((&one.from.as_ref()?.0, &one.places)))
        .flat_map(|(user, places)| places.iter().map(move |place| (user, place)))
        .collect();
    let mut found = Vec::new();
    for (at, one) in all.iter().enumerate() {
        let (after, Some(from)) = (&one.after, &one.from) else {
            continue;
        };
        if after.is_empty() || after.iter().any(|name| here.contains(&(&from.0, name))) {
            continue;
        }
        // Something older from the same device has to be here, or this device came later than that.
        let earlier = all[..at]
            .iter()
            .rposition(|other| other.from.as_ref() == Some(from) && is_before(other, after));
        let Some(earlier) = earlier else { continue };
        let blank = all[earlier..at]
            .iter()
            .any(|other| other.is_blank && other.sender == one.sender);
        // What a blocked person writes isn't passed on, because this user wants it so.
        let was_blocked = blocked
            .get(&from.0)
            .is_some_and(|until| *until > all[earlier].at);
        // The chat says already that this device was away for so long that the server kept nothing.
        let was_away = away
            .iter()
            .any(|away| away.from < one.at && away.to > all[earlier].at);
        // What was said while this user wasn't in the chat wasn't for them, and a device that hadn't heard of it yet went on
        // with the same key.
        let was_out = all[earlier..at].iter().any(|other| other.is_out);
        if !blank
            && !was_blocked
            && !was_away
            && !was_out
            && now.saturating_sub(all[earlier].at) < longest
        {
            found.push(at);
        }
    }
    found
}

/// Whether this says that the user left, or was taken out.
fn is_out(event: &TimelineEvent, own: Option<&UserId>) -> bool {
    let who: Option<String> = read(event, "state_key");
    if who.is_none() || who.as_deref() != own.map(UserId::as_str) {
        return false;
    }
    let membership = read::<Value>(event, "content").map(|content| content["membership"].clone());
    membership.is_some_and(|now| now == "leave" || now == "ban")
}

/// Whether a message was sent before the one of these names, by the same device.
fn is_before(one: &One, names: &[String]) -> bool {
    let is_before = |place: &String| names.iter().all(|name| is_place_before(place, name));
    !one.places.is_empty() && one.places.iter().all(is_before)
}

fn is_place_before(place: &str, name: &str) -> bool {
    let split = |name: &str| {
        let (session, index) = name.rsplit_once(':')?;
        Some((session.to_owned(), index.parse::<u32>().ok()?))
    };
    let (Some(place), Some(name)) = (split(place), split(name)) else {
        return false;
    };
    // A device uses one session after the other.
    place.0 != name.0 || place.1 < name.1
}

/// From whom something is missing in a chat, and when the message after it was sent. That one can be
/// a reaction, which stands somewhere else.
#[derive(Debug, Serialize)]
pub(crate) struct Missing {
    from: OwnedUserId,
    at: u64,
}

/// A message that was written at another time than the server says, or that it passed on late.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Late {
    event: OwnedEventId,
    written: u64,
    /// The server gives another time.
    disagrees: bool,
    /// Not a message, but a change of this one.
    changes: Option<OwnedEventId>,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Twice {
    event: OwnedEventId,
    /// Not a message, but a change of this one.
    changes: Option<OwnedEventId>,
}

/// Somebody reacted to a message with this name that said something else.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct OtherWords {
    event: OwnedEventId,
    by: OwnedUserId,
}

#[derive(Debug, Serialize)]
pub(crate) struct Withheld {
    missing: Vec<Missing>,
    late: Vec<Late>,
    moved: Vec<OwnedEventId>,
    /// Their sender made two of them with the same name.
    not_the_only_one: Vec<Twice>,
    other_words: Vec<OtherWords>,
    renamed: Vec<NewName>,
}

/// The newest events that this device has of a chat, as far back as somebody has scrolled. What the server
/// left out there would otherwise be a part of the chat like any other.
pub(crate) async fn newest(room: &Room, on_the_screen: usize) -> Result<Vec<TimelineEvent>> {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return Ok(Vec::new());
    };
    // Something older has to be there, too, or nothing can be missing.
    let many = on_the_screen.saturating_add(NEWEST / 2).clamp(NEWEST, MOST);
    let events = cache.newest_events(room.room_id(), many).await;
    events.map_err(internal)
}

/// Those that say who is out of the group, each word once.
///
/// All messages of whoever took somebody out say it, for a month, and to look into it takes a while.
/// Only until when they had heard nothing else differs, so the one that says the latest time counts. Of the same
/// it's the newest one, because nobody can say it of a time after their message.
pub(crate) fn who_is_out_once(events: &[TimelineEvent]) -> Vec<&TimelineEvent> {
    let words = events.iter().map(|event| {
        let kind = event.raw().get_field::<String>("type").ok().flatten();
        if kind.as_deref() == Some(OUT) {
            return Some((format!("{:?}", event.event_id()), 0));
        }
        let content = event
            .raw()
            .get_field::<BTreeMap<String, Box<RawValue>>>("content");
        let content = content.ok().flatten()?;
        let (word, info) = (content.get(OUT)?, event.encryption_info()?);
        let sure = &info.verification_state;
        let (word, still) = without_when(word.get());
        let word = format!("{} {:?} {sure:?} {word}", info.sender, info.sender_device);
        Some((word, still))
    });
    let last = last_of_each(words.collect());
    last.into_iter().map(|at| &events[at]).collect()
}

/// The same word, and the latest time until when somebody is out by it.
fn without_when(word: &str) -> (String, u64) {
    let Ok(mut all) = serde_json::from_str::<Vec<Value>>(word) else {
        return (word.to_owned(), 0);
    };
    let still = all.iter_mut().filter_map(|one| {
        // Of whom it says so stays a part of it.
        one.get_mut("still")
            .and_then(|still| std::mem::replace(still, json!(true)).as_u64())
    });
    let still = still.max().unwrap_or(0);
    (json!(all).to_string(), still)
}

/// Where each word stands with the latest time, and for the last time with that.
fn last_of_each(words: Vec<Option<(String, u64)>>) -> Vec<usize> {
    let mut best: BTreeMap<String, (u64, usize)> = BTreeMap::new();
    for (at, word) in words.into_iter().enumerate() {
        if let Some((word, still)) = word {
            let best = best.entry(word).or_default();
            *best = (*best).max((still, at));
        }
    }
    let mut last: Vec<_> = best.into_values().map(|(_, at)| at).collect();
    last.sort_unstable();
    last
}

pub(crate) async fn in_chat(
    room: &Room,
    events: &[TimelineEvent],
    away: &[Absence],
) -> Result<Withheld> {
    let client = room.client();
    let changed = changed(events);
    let own = client.user_id().map(ToOwned::to_owned);
    let with_changes = |(event, changes): (&TimelineEvent, &Option<OwnedEventId>)| One {
        changes: changes.clone(),
        is_out: is_out(event, own.as_deref()),
        ..One::new(event)
    };
    let all: Vec<One> = events.iter().zip(&changed).map(with_changes).collect();
    let mut missing = Vec::new();
    let (blocked, kept) = (
        blocked(&client).await?,
        crate::absence::files_last(&client).await,
    );
    for at in suspicious(&all, &blocked, away, there(), longest(kept)) {
        let Some(sender) = &all[at].sender else {
            continue;
        };
        // It can have been here and be gone since, like one that disappeared. And without its key nobody
        // knows whether it was meant for this device.
        let encryption = client.encryption();
        let mut never = true;
        for name in &all[at].after {
            let was_here = encryption.was_opened(room.room_id(), sender, name).await?;
            never = was_here == Some(false);
            if !never {
                break;
            }
        }
        if never {
            missing.push(Missing {
                from: sender.clone(),
                at: all[at].at,
            });
        }
    }
    let mut other = Vec::new();
    for (one, info) in other_words(events) {
        if !blocked.contains_key(&one.by) && names::is_from_them(&client, info).await {
            other.push(one);
        }
    }
    other.sort_unstable();
    other.dedup();
    Ok(Withheld {
        not_the_only_one: twice(events, &changed),
        other_words: other,
        renamed: names::renamed(room, events).await?,
        missing,
        late: late(&all),
        moved: moved(&all),
    })
}

/// An event as it's opened, for tests: `{"sender": "@ann:x", "event_id": "$1", …}`.
#[cfg(test)]
pub(crate) fn opened(event: Value) -> TimelineEvent {
    use matrix_sdk::{
        deserialized_responses::{
            AlgorithmInfo, DecryptedRoomEvent, EncryptionInfo, VerificationState,
        },
        ruma::serde::Raw,
    };
    let info = EncryptionInfo {
        sender: event["sender"].as_str().unwrap().try_into().unwrap(),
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
        event: Raw::new(&event).unwrap().cast_unchecked(),
        encryption_info: std::sync::Arc::new(info),
        unsigned_encryption_info: None,
    };
    TimelineEvent::from_decrypted(opened, None)
}

#[cfg(test)]
mod tests {
    use matrix_sdk::{
        deserialized_responses::TimelineEvent,
        ruma::{OwnedEventId, device_id, event_id, serde::Raw, user_id},
    };
    use matrix_sdk_base::crypto::olm::{BELONGS_TO, PLACE, SALT, WRITTEN, fingerprint};
    use serde_json::{Value, json};

    use super::{
        Absence, Blocked, DAY, LONGEST, NOT_THE_ONLY_ONE, One, longest, opened, other_words,
    };

    #[test]
    fn who_had_other_words_when_they_reacted_is_told() {
        let message = |id: &str, words: &str, place: &str| {
            opened(json!({
                "type": "m.room.message", "event_id": id, "sender": "@mallory:x", "origin_server_ts": 1,
                "content": { "msgtype": "m.text", "body": words, SALT: "salt" }, PLACE: place,
            }))
        };
        let pay = message("$1", "I’ll pay", "session:7");
        let not = message("$1", "I won’t pay", "session:7");
        let reaction = |names: Value| {
            let (name, print) = fingerprint(pay.raw()).unwrap();
            opened(json!({
                "type": "m.reaction", "event_id": "$2", "sender": "@bob:x", "origin_server_ts": 2,
                "content": {
                    "m.relates_to": { "rel_type": "m.annotation", "event_id": "$1", "key": "👍" },
                    BELONGS_TO: names, name: print,
                },
            }))
        };
        let right = || reaction(json!("session:7"));
        assert!(other_words(&[pay.clone(), right()]).is_empty());
        let both = [not.clone(), right()];
        let found = other_words(&both);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].0.event.as_str(), found[0].0.by.as_str()),
            ("$1", "@bob:x")
        );
        // The server gave another message this name, and Bob is right.
        assert!(other_words(&[not.clone(), reaction(json!("session:3"))]).is_empty());
        assert!(other_words(&[right()]).is_empty());
    }

    #[test]
    fn a_change_with_a_false_time_is_told_of_at_its_message() {
        let message = opened(json!({
            "type": "m.room.message", "event_id": "$1", "sender": "@ann:x", "origin_server_ts": 1_000,
            "content": {}, PLACE: "a:0",
        }));
        let change = |sender: &str, of: &str| {
            opened(json!({
                "type": "m.room.message", "event_id": "$2", "sender": sender, "origin_server_ts": 1_000,
                "content": { "m.relates_to": { "rel_type": "m.replace", "event_id": "$1" }, BELONGS_TO: of },
                WRITTEN: 90_000_000, NOT_THE_ONLY_ONE: true,
            }))
        };
        let of = |change: TimelineEvent| {
            let events = [message.clone(), change];
            let changed = super::changed(&events);
            assert_eq!(super::twice(&events, &changed)[0].changes, changed[1]);
            changed[1].clone()
        };
        assert_eq!(
            of(change("@ann:x", "a:0")).as_deref(),
            Some(event_id!("$1"))
        );
        // Somebody else, or the server, says that it changes Ann's.
        assert_eq!(of(change("@mallory:x", "a:0")), None);
        assert_eq!(of(change("@ann:x", "a:5")), None);
    }

    fn one(place: &str, after: &str) -> One {
        let some = |text: &str| text.split_whitespace().map(ToOwned::to_owned).collect();
        let user = user_id!("@ann:x").to_owned();
        One {
            from: Some((user.clone(), Some(device_id!("PHONE").to_owned()))),
            sender: Some(user),
            places: some(place),
            after: some(after),
            is_blank: false,
            at: 1000,
            event: Some(event_id!("$one").to_owned()),
            written: None,
            changes: None,
            is_out: false,
        }
    }

    fn ruma_id(id: &str) -> OwnedEventId {
        id.try_into().unwrap()
    }

    fn suspicious(all: &[One], now: u64) -> Vec<usize> {
        super::suspicious(all, &Blocked::new(), &[], now, LONGEST)
    }

    fn blank() -> One {
        One {
            from: None,
            is_blank: true,
            ..one("", "")
        }
    }

    #[test]
    fn a_word_that_every_message_says_is_looked_into_once() {
        let mut words = vec![Some(("ben is out".to_owned(), 0)); 500];
        words[3] = None;
        assert_eq!(super::last_of_each(words.clone()), [499]);
        words[498] = Some(("cleo is out, too".to_owned(), 0));
        words[499] = None;
        assert_eq!(super::last_of_each(words), [497, 498]);
        // Each ten minutes it says so of a later time.
        let word = |still: u64| format!(r#"[{{"user":"@ben:x","at":7,"still":{still}}}]"#);
        let hours = [10, 20, 30, 20].map(|still| Some(super::without_when(&word(still))));
        assert_eq!(super::last_of_each(hours.to_vec()), [2]);
        let nobody_knows = super::without_when(r#"[{"user":"@ben:x","at":7}]"#);
        let both = vec![Some(super::without_when(&word(10))), Some(nobody_knows)];
        assert_eq!(super::last_of_each(both), [0, 1]);
        assert!(super::last_of_each(Vec::new()).is_empty());
    }

    #[test]
    fn only_what_nothing_else_explains_is_missing() {
        let none: [usize; 0] = [];
        let now = 5000;
        let all = || {
            vec![
                one("a:0", ""),
                one("a:1", "a:0"),
                one("a:3", "a:2"),
                one("b:0", "a:3"),
                one("b:1", "b:0"),
            ]
        };
        assert_eq!(suspicious(&all(), now), [2]);
        // Somebody else who got it says that theirs is that one.
        let mut hidden = all();
        let mut theirs = one("a:2", "a:1");
        theirs.from.as_mut().unwrap().0 = user_id!("@eve:example.org").to_owned();
        hidden.insert(1, theirs);
        assert_eq!(suspicious(&hidden, now), [3]);
        // Indices alone say nothing: a device can use one up without sending anything.
        let mut complete = all();
        complete[2] = one("a:3", "a:1");
        assert_eq!(suspicious(&complete, now), none);

        // It went out more than once, and one of these is here, or none.
        for (names, found) in [
            ("a:2 a:1", vec![]),
            ("a:0 a:1", vec![]),
            ("a:2 x:7", vec![2]),
        ] {
            let mut twice = all();
            twice[2] = one("a:3", names);
            assert_eq!(suspicious(&twice, now), found, "{names}");
        }

        // The last of a session, and the first of the next.
        let mut last = all();
        last[2] = one("a:3", "a:1");
        last.remove(3);
        assert_eq!(suspicious(&last, now), [3]);

        // Nothing older is here: this device came later.
        assert_eq!(suspicious(&all()[2..], now), none);
        // Or this user wasn't in the chat in between, and a device that hadn't heard of it went on with the same key.
        for at in 0..2 {
            let mut out = all();
            let mut left = one("", "");
            (left.from, left.is_out) = (None, true);
            out.insert(at + 1, left);
            let found = if at == 0 { vec![3] } else { vec![] };
            assert_eq!(suspicious(&out, now), found, "{at}");
        }
        // Something was deleted there, or can't be opened.
        let mut deleted = all();
        deleted.insert(2, blank());
        assert_eq!(suspicious(&deleted, now), none);
        // The server may have deleted it.
        assert_eq!(suspicious(&all(), LONGEST + 2000), none);
        assert_eq!(longest(30 * DAY), LONGEST);
        assert_eq!((longest(7 * DAY), longest(DAY)), (5 * DAY, 5 * DAY));
        // They were blocked meanwhile.
        for (until, found) in [(2000, vec![]), (500, vec![2])] {
            let blocked = Blocked::from([(user_id!("@ann:x").to_owned(), until)]);
            assert_eq!(
                super::suspicious(&all(), &blocked, &[], now, LONGEST),
                found
            );
        }
        // This device was away for longer than the server keeps messages.
        for (to, found) in [(2000, vec![]), (500, vec![2])] {
            let away = [Absence {
                from: 100,
                to,
                days: 7,
            }];
            let blocked = Blocked::new();
            assert_eq!(
                super::suspicious(&all(), &blocked, &away, now, LONGEST),
                found
            );
        }
        // From another device.
        let mut other = all();
        other[2].from.as_mut().unwrap().1 = Some(device_id!("LAPTOP").to_owned());
        assert_eq!(suspicious(&other, now), none);
    }

    #[test]
    fn a_message_that_was_held_back_for_long_is_late() {
        let at = 100_000_000;
        let one = |written: Option<u64>| One {
            at,
            written,
            ..one("a:0", "")
        };
        for (written, late) in [
            (None, false),
            (Some(at - 60_000), false),
            (Some(at + 60_000), false),
            (Some(at - 3_600_000), true),
            // The server says that it's older than it is.
            (Some(at + 3_600_000), true),
        ] {
            assert_eq!(
                super::late(&[one(written)]).len(),
                usize::from(late),
                "{written:?}"
            );
        }
    }

    #[test]
    fn a_message_that_was_held_back_is_late_with_its_true_time_too() {
        let one = |id: &str, at: u64, written: u64| One {
            event: Some(ruma_id(id)),
            at,
            written: Some(written),
            ..one("a:0", "")
        };
        let hour = 3_600_000;
        let found = super::late(&[
            one("$question", 9 * hour, 9 * hour),
            // The server says that it's from tomorrow. That says nothing about the next ones.
            one("$wrong", 9 * hour, 30 * hour),
            one("$near", 9 * hour - 60_000, 9 * hour - 60_000),
            one("$yes", 5 * hour, 5 * hour),
            one("$then", 9 * hour, 9 * hour),
        ]);
        let found: Vec<_> = found
            .iter()
            .map(|late| (late.event.as_str(), late.disagrees))
            .collect();
        assert_eq!(found, [("$wrong", true), ("$yes", false)]);
    }

    /// Somebody writes that their message is from the future, as far as nobody doubts it.
    #[test]
    fn nobody_makes_the_messages_of_others_late() {
        let one = |at: u64, written: u64| One {
            at,
            written: Some(written),
            ..one("a:0", "")
        };
        let at = 100_000_000;
        let all = [one(at, at + 599_900), one(at + 50, at - 1000)];
        assert_eq!(super::late(&all), []);
    }

    #[test]
    fn a_message_with_thousands_of_names_gives_nobody_work() {
        let after = |many: usize| {
            let names: Vec<_> = (0..many).map(|at| format!("a:{at}")).collect();
            let event = serde_json::json!({
                "type": "m.room.message", "sender": "@ann:x", "event_id": "$x",
                "origin_server_ts": 1, "content": {}, super::AFTER: names,
            });
            let event = Raw::new(&event).unwrap().cast_unchecked();
            super::names(&TimelineEvent::from_plaintext(event), super::AFTER).len()
        };
        assert_eq!((after(16), after(17), after(8000)), (16, 0, 0));
    }

    #[test]
    fn two_answers_that_change_places_are_noticed() {
        let one = |id: &str, place: &str, after: &str| One {
            event: Some(ruma_id(id)),
            ..one(place, after)
        };
        let first = || one("$first", "a:1", "a:0");
        let second = || one("$second", "a:2", "a:1");
        let third = || one("$third", "a:3", "a:7 a:2");
        assert!(super::moved(&[first(), second(), third()]).is_empty());
        assert_eq!(
            super::moved(&[second(), first(), third()]),
            [ruma_id("$first")]
        );
        assert_eq!(
            super::moved(&[first(), third(), second()]),
            [ruma_id("$second")]
        );
        // Somebody else says so.
        let mut theirs = third();
        theirs.from.as_mut().unwrap().0 = user_id!("@eve:x").to_owned();
        assert!(super::moved(&[first(), theirs, second()]).is_empty());
    }

    /// The server could put something there that nobody sees.
    #[test]
    fn only_what_shows_as_deleted_or_closed_explains_that_something_is_missing() {
        let blank = |kind: &str, more: serde_json::Value| {
            let mut event = serde_json::json!({
                "type": kind, "sender": "@ann:x", "event_id": "$x", "origin_server_ts": 1,
                "content": {},
            });
            let more = more.as_object().unwrap().clone();
            event.as_object_mut().unwrap().extend(more);
            let event = Raw::new(&event).unwrap().cast_unchecked();
            One::new(&TimelineEvent::from_plaintext(event)).is_blank
        };
        assert!(blank("m.room.encrypted", serde_json::json!({})));
        let state = serde_json::json!({ "state_key": "" });
        assert!(!blank("m.room.encrypted", state));
        for kind in ["x.y", "m.room.message", "org.matrix.msc3401.call.member"] {
            assert!(!blank(kind, serde_json::json!({})), "{kind}");
        }
    }
}
