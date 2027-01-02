//! Who belongs in a group.
//!
//! The server says who is in a chat, and it could put someone there whom nobody invited. Everyone's
//! app would give that person the keys of what is written next. So whoever lets somebody into a group
//! signs that, with the identity that their contacts know, and only people whom somebody in the group
//! let in get anything:
//!
//! ```text
//! io.github.orion2809.people, one for each member who let somebody in:
//!   words:     { "people": { <user>: [<how often they were let in>, <how often they went>,
//!                <when they were let in last, in milliseconds since 1970>,
//!                <fingerprint of their identity>] } }
//!   signature: both kinds of signatures over the words, the chat and the user
//! ```
//!
//! Whoever accepts an invitation believes the one who invited them, and from there on each one whom
//! somebody among these people let in. A person who went or was taken out is out until somebody lets
//! them in once more, which counts one higher: the word from before doesn't bring them back. The time says
//! when that was: the news that somebody left can reach a device after the word that lets them in again.
//!
//! The same words stand signed in the account, so that the user's other devices know it too.
//! Once one of them was removed, the others tell each other encrypted instead.
//!
//! They also say as whom each of these people is known, by the fingerprint of the identity. Whoever sees
//! somebody for the first time has only the server to ask who that is. If the others in the group know
//! somebody else under that name, the app asks before anything is sent.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    pin::pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{StreamExt, future::join_all};
use matrix_sdk::{
    Client, Room, RoomMemberships, RoomState, WeakClient,
    encryption::identities::Device,
    room::RoomMember,
    ruma::{
        OwnedRoomId, OwnedUserId, RoomId, UserId,
        api::client::state::get_state_event_for_key,
        events::{
            AnyRoomAccountDataEvent, AnySyncStateEvent, AnySyncTimelineEvent,
            RoomAccountDataEventType, StateEventType, SyncStateEvent,
            room::member::MembershipState,
        },
        serde::Raw,
    },
};
use matrix_sdk_base::{
    crypto::olm::WRITTEN,
    deserialized_responses::{EncryptionInfo, RawAnySyncOrStrippedState},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Active, Engine, Error, Result,
    clock::{is_to_come, there, to_sign, words_until},
    names::Picture,
    rooms,
};

/// In place of a person, for what this user's own devices noted.
const NOTE: &str = "note";
/// The words of a member are readable for the server, which knows who is in a chat anyway.
pub(crate) const PEOPLE: &str = "io.github.orion2809.people";
/// The type of the event that says who is out, and the name of what each message says about it.
pub(crate) const OUT: &str = "io.github.orion2809.out";
/// For how long all messages say it, and of how many people. After that they go on with the last few for a year:
/// somebody whose phone was off for longer than the server keeps messages would otherwise never hear of it, and with
/// the server's help whoever was taken out would still get the keys of what they write.
const SAID_FOR: u64 = 30 * 24 * 60 * 60 * 1000;
const SAID_FOR_LONG: u64 = 400 * 24 * 60 * 60 * 1000;
const OUT_LONG_AGO: usize = 5;
const MOST_OUT: usize = 20;
const BOOK: &str = "nacre.let_in.";
/// The groups that this device had before it kept books are noted once.
pub(crate) const STARTED: &[u8] = b"nacre.let_in";
/// The people of groups that are being made, in case the app ends before the server's answer.
/// The chats that were there when this began.
const STARTS_WITH: &[u8] = b"nacre.let_in.starts_with";
const BEGUN: &[u8] = b"nacre.let_in.being_made";
/// Nobody is let in so often. A word that says so counts for nothing, for everybody alike.
const MOST: u64 = 1 << 40;
/// So long the words of somebody who went are looked for.
const A_GOODBYE: u64 = 24 * 60 * 60 * 1000;
/// No name of a group is longer, in letters. All others say it again, next to their list of people.
const LONGEST_NAME: usize = 255;
/// So much of what one signs may be about people who are out. The server takes no more than 64 KB.
const ABOUT_THOSE_OUT: usize = 16_000;
/// And so much about everybody, without the signature and what the group is called.
const FOR_ALL: usize = 46_500;
/// So long the word on someone new may take to come after the news that they're there.
const ON_ITS_WAY: Duration = Duration::from_secs(5);
/// More than this isn't believed, in milliseconds.
const CLOCKS_DIFFER: u64 = 10_000;
/// The server tells its time in whole seconds.
const UNSURE: u64 = 2_000;
/// So many people are asked for their words at once.
const MOST_ASKED: usize = 20;
/// Before the server is asked again about the same people whom nobody let in.
const ASK_AGAIN: Duration = Duration::from_secs(5 * 60);
/// So long the question who somebody is waits for an answer of the server.
const WITHOUT_AN_ANSWER: Duration = Duration::from_secs(60);
/// So long it waits in a group that this user has only just come into.
const JUST_CAME: Duration = Duration::from_secs(20);
/// Before it is asked again if nobody's words came.
const ASK_SOON: Duration = Duration::from_secs(20);
/// How long each one leaves it to the others to say it, when somebody has gone whose words it was.
const ONE_BY_ONE: Duration = Duration::from_secs(4);
/// Who really comes and goes in a group does it less often.
const AGAIN_AN_HOUR: usize = 3;
/// How many wait for each other at most, one after the other.
const MOST_IN_LINE: usize = 45;
/// Before the same words are sent once more, because they haven't come back from the server.
const SEND_AGAIN: Duration = Duration::from_secs(30);

/// What a member says about the others.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Words {
    #[serde(rename = "in", default)]
    inside: BTreeMap<OwnedUserId, u64>,
    #[serde(rename = "out", default)]
    outside: BTreeMap<OwnedUserId, u64>,
    /// When somebody was let in the last time, by the server's clock.
    #[serde(default)]
    at: BTreeMap<OwnedUserId, u64>,
    /// When they went the last time, as far as this device knows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    gone: BTreeMap<OwnedUserId, u64>,
}

/// Fingerprints of people's identities.
type Who = BTreeMap<OwnedUserId, String>;

/// For each of those who are in a chat only by the word of others, whose word that was, and by which key.
type By = BTreeMap<OwnedUserId, Who>;

/// Whose word of those that this device went by is still theirs, by the key that it came with, and as whom
/// they're known now.
type Fine = BTreeMap<(OwnedUserId, String), String>;

/// After so long everybody who is online has heard that somebody was let in, in milliseconds.
const HEARD_BY_THEN: u64 = 10 * 60 * 1000;

/// So many are kept for each. If one of them turns out to be somebody else, the word of the next one counts.
const MOST_WORDS: usize = 3;

/// What a group is called, and since when. The server could swap two of them, and what was meant for
/// one would go to the other.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Named {
    name: String,
    at: u64,
}

impl Named {
    /// The later one counts. Of two from the same moment it has to be the same one for everybody, whichever the
    /// server hands out first.
    fn order(&self) -> (u64, &str) {
        (self.at, &self.name)
    }

    fn is_fine(&self) -> bool {
        self.name.chars().count() <= LONGEST_NAME
    }
}

/// What it looks like, and since when. The server shows no other picture then.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pictured {
    #[serde(flatten)]
    picture: Picture,
    at: u64,
}

impl Pictured {
    /// See [`Named::order`].
    fn order(&self) -> (u64, &str, &str) {
        (self.at, &self.picture.hash, &self.picture.url)
    }
}

/// What the group was called, or looked like, before this user changed it. It's kept until the server has the new one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Earlier<T> {
    was: Option<T>,
    #[serde(default)]
    is_unsure: bool,
    /// When they gave it others since then, which the server didn't have either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    waited: Vec<u64>,
}

impl<T: Clone> Earlier<T> {
    /// This user changes it, and the server didn't answer.
    fn note(earlier: &mut Option<Self>, now: Option<&T>, at: Option<u64>, is_unsure: bool) {
        match earlier {
            Some(earlier) => earlier.waited.extend(at),
            None => {
                let (was, waited) = (now.cloned(), Vec::new());
                *earlier = Some(Self {
                    was,
                    is_unsure,
                    waited,
                });
            }
        }
    }
}

/// When this user gave the group the last names, and the last pictures, that the server didn't take. They were no
/// admin any more. What their other devices, and the note in the account, still say of it doesn't count.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Refused {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    named: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pictured: BTreeSet<u64>,
}

impl Refused {
    const MOST: usize = 8;

    fn is_none(&self) -> bool {
        *self == Self::default()
    }

    fn add(&mut self, more: Self) {
        self.named.extend(more.named);
        self.pictured.extend(more.pictured);
        for all in [&mut self.named, &mut self.pictured] {
            while all.len() > Self::MOST {
                all.pop_first();
            }
        }
    }

    /// Returns whether there was any.
    fn take_out_of(&self, named: &mut Option<Named>, pictured: &mut Option<Pictured>) -> bool {
        let is_name = named.take_if(|one| self.named.contains(&one.at)).is_some();
        let pictured = pictured.take_if(|one| self.pictured.contains(&one.at));
        is_name || pictured.is_some()
    }
}

/// All that is signed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Written", into = "Written")]
struct Said {
    words: Words,
    who: Who,
    named: Option<Named>,
    pictured: Option<Pictured>,
    /// By whose word this device knew the others. Only what the user's own devices tell each other is asked
    /// for it, and without it that doesn't count: nobody could tell whom the user let in themselves.
    heard: Option<By>,
    /// Whom this user only takes for right themselves, and by which count. That brings in nobody for the others. They go
    /// on from that number when they let that person in, or it would count for everybody but this user.
    for_me: BTreeMap<OwnedUserId, u64>,
    /// Higher each time that somebody says it anew. The server can hand out older words later, and then these don't
    /// say any more as whom their author knows the others.
    number: u64,
}

/// How often they were let in and went, when they were let in the last time, and their fingerprint.
type One = (u64, u64, u64, String);

/// The same as it's written down. The server takes no more than 64 KB, so each name is in it only once.
#[derive(Clone, Serialize, Deserialize)]
struct Written {
    people: BTreeMap<OwnedUserId, One>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    named: Option<Named>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pictured: Option<Pictured>,
    /// Those whose word it was, and for each of `people`, one after the other, which of these, as in `,,0,0.2`.
    /// Whoever has none there is known without anybody's word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard: Option<(Vec<(OwnedUserId, String)>, String)>,
    /// When those of `people` went who are out, one after the other, as in `,,1767225600000`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    gone: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    for_me: BTreeMap<OwnedUserId, u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    number: u64,
}

fn is_zero(number: &u64) -> bool {
    *number == 0
}

impl From<Said> for Written {
    fn from(said: Said) -> Self {
        let mut people = BTreeMap::<OwnedUserId, One>::new();
        let mut gone = said.words.gone.clone();
        gone.retain(|user, _| said.words.outside.contains_key(user) && !said.words.has(user));
        for (user, often) in said.words.inside {
            people.entry(user).or_default().0 = often;
        }
        for (user, often) in said.words.outside {
            people.entry(user).or_default().1 = often;
        }
        for (user, at) in said.words.at {
            people.entry(user).or_default().2 = at;
        }
        for (user, name) in said.who {
            people.entry(user).or_default().3 = name;
        }
        let heard = said.heard.map(|heard| {
            let whose: BTreeSet<_> = heard.values().flatten().collect();
            let whose: Vec<_> = whose.into_iter().collect();
            let of = |user| {
                let by = heard.get(user)?.iter();
                let by = by.filter_map(|one| whose.binary_search(&one).ok());
                Some(by.map(|at| at.to_string()).collect::<Vec<_>>().join("."))
            };
            let all: Vec<_> = people
                .keys()
                .map(|user| of(user).unwrap_or_default())
                .collect();
            let whose = whose.into_iter();
            let whose = whose.map(|(user, name)| (user.clone(), name.clone()));
            (whose.collect(), all.join(","))
        });
        let gone = match gone.is_empty() {
            true => String::new(),
            false => {
                let at = people.keys().map(|user| gone.get(user));
                let at = at.map(|at| at.map(u64::to_string).unwrap_or_default());
                at.collect::<Vec<_>>().join(",")
            }
        };
        Self {
            people,
            named: said.named,
            pictured: said.pictured,
            heard,
            gone,
            for_me: said.for_me,
            number: said.number,
        }
    }
}

impl From<Written> for Said {
    fn from(written: Written) -> Self {
        let mut said = Self {
            named: written.named,
            pictured: written.pictured,
            number: written.number,
            for_me: written.for_me,
            heard: written.heard.map(|(whose, all)| {
                // Whoever isn't mentioned there isn't one of those whom the user let in.
                let all = all.split(',').map(Some).chain(std::iter::repeat(None));
                let people = written.people.keys().zip(all);
                let people = people.filter(|(_, by)| *by != Some(""));
                let whose = |at: &str| whose.get(at.parse::<usize>().ok()?).cloned();
                let people = people.map(|(user, by)| {
                    let by = by.unwrap_or_default().split('.').take(MOST_WORDS);
                    (user.clone(), by.filter_map(whose).collect())
                });
                people.collect()
            }),
            ..Self::default()
        };
        let gone = written.people.keys().zip(written.gone.split(','));
        let gone = gone.filter_map(|(user, at)| Some((user.clone(), at.parse().ok()?)));
        said.words.gone = gone.collect();
        for (user, (inside, outside, at, name)) in written.people {
            let numbers = [
                (&mut said.words.inside, inside),
                (&mut said.words.outside, outside),
                (&mut said.words.at, at),
            ];
            for (all, number) in numbers {
                if number > 0 {
                    all.insert(user.clone(), number);
                }
            }
            if !name.is_empty() {
                said.who.insert(user, name);
            }
        }
        said
    }
}

impl Said {
    /// Which numbers of somebody's comings and goings are used.
    fn most(&self, user: &UserId) -> u64 {
        let for_me = self.for_me.get(user).copied().unwrap_or(0);
        self.words.most(user).max(for_me)
    }

    /// Leave out whom nobody has seen in the chat, and say whether there was any. Everyone passes on
    /// what the others say. If somebody made up thousands of people, nobody's own words would fit on the
    /// server any more, and nobody could let anyone in.
    fn only_about(&mut self, seen: &BTreeSet<OwnedUserId>) -> bool {
        let words = &mut self.words;
        let mut all = true;
        for people in [
            &mut words.inside,
            &mut words.outside,
            &mut words.at,
            &mut words.gone,
        ] {
            let before = people.len();
            people.retain(|user, _| seen.contains(user));
            all &= people.len() == before;
        }
        self.who.retain(|user, _| seen.contains(user));
        !all
    }

    /// If nobody says by whose word they are in it, that counts for nothing.
    fn without_nameless(&mut self) {
        let inside = &mut self.words.inside;
        match &self.heard {
            Some(heard) => {
                inside.retain(|user, _| heard.get(user).is_none_or(|by| !by.is_empty()));
            }
            None => inside.clear(),
        }
    }
}

/// What this device knows about who belongs in a chat.
/// See [`Book::forget_whom_nobody_saw`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct OnTrust {
    /// The mark of the device that said it, or [`NOTE`].
    by: String,
    /// This device has seen the whole list of who is in the chat, and they weren't on it.
    #[serde(default)]
    missing: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    #[serde(flatten)]
    words: Words,
    /// Words that count, from when this device couldn't ask who is in the chat. They're read again once
    /// it knows, also if whoever said them is out by that time. But then no more: they could name
    /// somebody who only comes after that.
    #[serde(default)]
    partly: BTreeMap<String, String>,
    /// Those whom this user let in. The others in the chat have to hear of it.
    #[serde(default)]
    mine: BTreeSet<OwnedUserId>,
    /// Of whom this user said that they belong here after all, and by which count. That holds for nobody else, and
    /// ends with the next time that somebody lets them in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    for_me: BTreeMap<OwnedUserId, u64>,
    /// This user's own words there could be read since they have this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own_words_of: Option<String>,
    /// Those whose invitation this user accepted. They also say who is out.
    #[serde(default)]
    hosts: BTreeSet<OwnedUserId>,
    /// The words of others that are in here already.
    #[serde(default)]
    read: BTreeMap<String, String>,
    /// As whom each of those knows the people here.
    #[serde(default)]
    who: BTreeMap<String, Who>,
    /// Which of the words of each of those that is from: by whom they were signed, their number, and their name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    who_from: BTreeMap<String, (String, u64, String)>,
    #[serde(default)]
    named: Option<Named>,
    /// This user gave it that name.
    #[serde(default)]
    named_here: bool,
    /// Only the person who invited this user says so, and they may not name it. It's good enough for this
    /// device, but this user, who may, doesn't say it to the others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    named_unsure: bool,
    #[serde(default)]
    pictured: Option<Pictured>,
    /// This user gave it that picture.
    #[serde(default)]
    pictured_here: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pictured_unsure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    named_before: Option<Earlier<Named>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pictured_before: Option<Earlier<Pictured>>,
    #[serde(default, skip_serializing_if = "Refused::is_none")]
    refused: Refused,
    /// Who belongs here only by an invitation, as long as it hasn't led into the group, or this device is new and its
    /// user's others can know better. Nobody else hears of them until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invited_by: Option<OwnedUserId>,
    /// The same about people who are out, with how often they had gone before that.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    out_unsure: BTreeMap<OwnedUserId, u64>,
    /// The chat was here before there were books: whoever is in it then belongs in it.
    #[serde(default)]
    from_before: bool,
    /// Who was in it then, and since when, as long as another device's note counts instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    were_here: Vec<(OwnedUserId, Option<u64>)>,
    /// Those who were in it then.
    #[serde(default)]
    old: BTreeSet<OwnedUserId>,
    /// Those who said themselves that they had left, while the server still showed them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    said_so: BTreeSet<OwnedUserId>,
    /// This user knew better then. Until the server shows them leave, they can't say it once more: it stops
    /// everyone from writing.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    stay: BTreeSet<OwnedUserId>,
    /// Whom this user took out, and what the others hear about it with each message.
    #[serde(default)]
    out_here: BTreeMap<OwnedUserId, Out>,
    /// Those of them whom the user took out on this device. Of the others it only heard.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    out_by_hand: BTreeSet<OwnedUserId>,
    /// Whom this user is taking out: how often they had gone before that, and whether somebody else has said
    /// meanwhile that they're out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    taking_out: BTreeMap<OwnedUserId, (u64, bool)>,
    /// Those of them of whom it isn't sure that the server took them out and the others heard of it, with the
    /// time at which they had come.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    half_out: BTreeMap<OwnedUserId, Option<u64>>,
    /// Those whom somebody let in who was gone by the time this device heard of it. That's good enough
    /// for this device, but not for saying it to the others.
    #[serde(default)]
    late: BTreeSet<OwnedUserId>,
    /// Whom this user let in and couldn't invite then. The others heard of the first only.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    not_come: BTreeSet<OwnedUserId>,
    /// Those who are only known to belong here because these said so first, and by whose key that was. The
    /// server can show somebody else under an address later, and then those weren't their words.
    #[serde(
        rename = "by_word",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    through: By,
    /// Those whom only another device of this user named, and who weren't in the chat then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    on_trust: BTreeMap<OwnedUserId, OnTrust>,
    /// Whom this user let in on another device, until they come.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    awaited: BTreeSet<OwnedUserId>,
    /// Who went, while nobody has looked yet at whom they let in before that.
    #[serde(default)]
    goodbyes: BTreeMap<OwnedUserId, Goodbye>,
    /// As whom this device knew them without its user's other devices. Whoever told it that can be gone by now.
    #[serde(default, skip_serializing_if = "Who::is_empty")]
    knew: Who,
    /// What all of the user's others have heard from this device about it, encrypted. What the server says
    /// that they have doesn't count for that.
    #[serde(rename = "told_them", default, skip_serializing_if = "Option::is_none")]
    told: Option<Told>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Goodbye {
    /// When they went, as they or the server say.
    at: u64,
    /// When this device heard of it, by the server's clock. Whoever comes after that isn't let in by
    /// somebody who's out.
    heard: u64,
    /// Those who were there then, or invited.
    with: BTreeSet<OwnedUserId>,
    /// That's all of them.
    #[serde(default)]
    is_whole: bool,
}

/// Somebody is out of a group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Out {
    user: OwnedUserId,
    /// When they went, by the server's clock.
    at: u64,
    /// How often they had been let in by then, if whoever says it knows. That doesn't hang on any clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    often: Option<u64>,
    /// Until when whoever says it had heard nothing else, by the server's clock. A message can have been written long
    /// before it's encrypted, and only its words say when that was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    still: Option<u64>,
}

/// How often each of them was let in and out, and whether this device only heard so. As whom it knows them. And
/// the name of the rest.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Told {
    people: BTreeMap<OwnedUserId, (u64, u64, bool)>,
    #[serde(default)]
    who: Who,
    rest: String,
}

/// Where the book has as whom another device of this user knows the others.
fn place_of_device(mark: &str) -> String {
    format!("device {mark}")
}

fn device_in(place: &str) -> Option<&str> {
    place.strip_prefix("device ")
}

impl Book {
    /// As whom the others in the group know this person, and the note of the user's own devices. And who says so.
    fn said_by<'a>(&'a self, user: &'a UserId) -> impl Iterator<Item = (&'a String, &'a String)> {
        let counts = move |place: &str| {
            let from = UserId::parse(place);
            from.map_or(place == NOTE, |from| from != *user && self.words.has(&from))
        };
        let all = self.who.iter().filter(move |(place, _)| counts(place));
        all.filter_map(move |(place, who)| Some((place, who.get(user)?)))
    }

    /// Whether another device of this user said that it knows this person as that, one that `counts`. It's no
    /// reason to doubt somebody if one says something else: it may have been off for a long time.
    fn is_known_by_device(&self, user: &UserId, name: &str, counts: impl Fn(&str) -> bool) -> bool {
        self.who.iter().any(|(place, who)| {
            who.get(user).is_some_and(|one| one == name) && device_in(place).is_some_and(&counts)
        })
    }
}

impl Book {
    /// Whom this user took out, as their messages say it.
    fn out_to_say(&self, now: u64) -> Vec<Out> {
        let all = self.out_here.values();
        let mut all: Vec<_> = all.filter(|out| !self.words.has(&out.user)).collect();
        all.sort_by_key(|out| u64::MAX - out.at);
        let is_said = |(before, out): &(usize, &Out)| {
            let ago = now.saturating_sub(out.at);
            ago <= SAID_FOR || *before < OUT_LONG_AGO && ago <= SAID_FOR_LONG
        };
        let said = all.into_iter().enumerate().filter(is_said);
        said.map(|(_, out)| out.clone()).collect()
    }

    /// Another device of this user took somebody out.
    fn say_out_too(&mut self, out: Out) {
        let known = self.out_here.get(&out.user);
        // How often they came and went is in another message, which the server can hand out later than this one.
        let inside = self.words.inside.get(&out.user).copied().unwrap_or(0);
        let is_back = self.words.has(&out.user) && out.often.is_none_or(|often| often < inside);
        if !is_back && known.is_none_or(|known| known.at < out.at) {
            self.out_here.insert(out.user.clone(), out);
            self.only_newest_out();
        }
    }

    /// The newest ones are enough, and a message shouldn't get long.
    fn only_newest_out(&mut self) {
        while self.out_here.len() > MOST_OUT {
            // A device that isn't the user's any more could name as many as it likes.
            let by_hand = |out: &&Out| (self.out_by_hand.contains(&out.user), out.at);
            let oldest = self.out_here.values().min_by_key(by_hand);
            let Some(oldest) = oldest.map(|out| out.user.clone()) else {
                break;
            };
            self.out_here.remove(&oldest);
        }
        let out_here = &self.out_here;
        self.out_by_hand.retain(|user| out_here.contains_key(user));
    }

    /// Whom this user took out since they signed that. The messages say it for a while only, and of a few.
    fn took_out_since<'a>(&'a self, signed: &'a Words) -> impl Iterator<Item = &'a OwnedUserId> {
        let often = |words: &Words, user: &UserId| words.outside.get(user).copied().unwrap_or(0);
        let all = self.out_here.keys();
        all.filter(move |user| {
            !self.words.has(user) && often(&self.words, user) > often(signed, user)
        })
    }
}

impl Book {
    /// Whether whoever invited this user knows somebody as `now`, and who says something else.
    fn told_by_host(
        &self,
        user: &UserId,
        fits: impl Fn(&String) -> bool,
    ) -> (bool, Vec<OwnedUserId>) {
        let (mut by_host, mut others) = (false, Vec::new());
        for (place, who) in &self.who {
            let Ok(from) = UserId::parse(place.as_str()) else {
                continue;
            };
            if let Some(name) = who.get(user)
                && from != *user
                && self.words.has(&from)
            {
                if !fits(name) {
                    others.push(from);
                } else if self.hosts.contains(&from) {
                    by_host = true;
                }
            }
        }
        (by_host, others)
    }

    /// The chat was here before there were books, and these are in it.
    fn were_there(&mut self, there: Vec<(OwnedUserId, Option<u64>)>, own: &UserId) {
        for (user, since) in there {
            // Another device can have said meanwhile that they're out.
            let is_known =
                self.words.inside.contains_key(&user) || self.words.outside.contains_key(&user);
            if user != own && !is_known {
                self.words.let_in(&user);
                // They can have left while this device was away, and the news of it comes later than this.
                match since {
                    Some(at) => self.words.at.insert(user.clone(), at.min(right_now())),
                    None => self.words.at.remove(&user),
                };
                self.old.insert(user);
            }
        }
        self.from_before = false;
        self.were_here.clear();
    }

    /// Those who were just there, before there were books. That's what the server said back then.
    fn only_there(&self, user: &UserId) -> bool {
        self.old.contains(user) && !self.mine.contains(user) && !self.hosts.contains(user)
    }

    /// What this device can say to the user's others. They may have looked at a chat from before earlier than
    /// this one, and whoever they didn't find in it came later.
    fn for_own_devices(&self, noted: Option<&Words>) -> Words {
        let mut words = self.words.clone();
        if let Some(noted) = noted {
            words
                .inside
                .retain(|user, _| !self.only_there(user) || noted.inside.contains_key(user));
        }
        words
    }

    /// Words that count although their author is out, see `partly`.
    fn counts_partly(&self, place: &str, name: &String, user: &UserId) -> bool {
        self.partly.get(place) == Some(name) && !self.went_long_ago(user)
    }

    /// What somebody said until then brings in nobody any more.
    fn went_long_ago(&self, user: &UserId) -> bool {
        let went = self.words.gone.get(user).filter(|_| !self.words.has(user));
        went.is_some_and(|went| crate::clock::there_at_least() >= went.saturating_add(A_GOODBYE))
    }

    /// This user takes them for right, and that says nothing to anybody else.
    fn is_only_for_me(&self, user: &UserId) -> bool {
        let count = self.for_me.get(user);
        count.is_some() && self.words.has(user) && self.words.inside.get(user) == count
    }

    /// The same with the numbers that nobody else has used. They stay used when that person is taken out.
    fn all_for_me(&self) -> BTreeMap<OwnedUserId, u64> {
        let all = self.for_me.iter();
        let all = all.filter(|(user, often)| self.words.most(user) == **often);
        all.map(|(user, often)| (user.clone(), *often)).collect()
    }

    /// Another device of this user says so, in one way or the other. `before` that it didn't stand here.
    fn hear_for_me(&mut self, said: BTreeMap<OwnedUserId, u64>, before: &Words) {
        for (user, often) in said {
            let is_news = before.inside.get(&user) < Some(&often)
                || !self.through.contains_key(&user) && !self.by_themselves(&user);
            if is_news && self.words.inside.get(&user) == Some(&often) {
                self.for_me.insert(user, often);
            }
        }
    }

    /// This user says so, and nobody let them in.
    fn they_belong(&mut self, user: &UserId, for_all: bool) {
        let knew = self.words.has(user) && self.by_themselves(user);
        self.words.let_in(user);
        self.through.remove(user);
        if for_all {
            self.mine.insert(user.to_owned());
            self.for_me.remove(user);
        } else if !knew && let Some(often) = self.words.inside.get(user) {
            self.for_me.insert(user.to_owned(), *often);
        }
        // This is more than having been there.
        self.old.remove(user);
    }

    /// This user knows of them without anybody's word.
    fn by_themselves(&self, user: &UserId) -> bool {
        [&self.mine, &self.hosts, &self.old]
            .iter()
            .any(|all| all.contains(user))
    }

    /// Whether this device knows who belongs in the group, and this one doesn't, or not any more.
    fn knows_better_than(&self, host: &UserId, own: &UserId) -> bool {
        let others = self.words.inside.keys();
        let mut others = others.filter(|user| *user != host && *user != own);
        !self.words.has(host)
            && (self.words.was_taken_out(host) || others.any(|user| self.words.has(user)))
    }

    /// Take in what somebody says, and note by whose word that is. What the user's own devices say can
    /// rest on what others said as well, and this device's own words come back to it.
    fn take_in(&mut self, words: &Words, by: &By) {
        let before = self.words.clone();
        self.words.take_in(words);
        for (user, often) in &words.inside {
            if let Some(by) = by.get(user).filter(|_| words.has(user))
                && self.for_me.get(user).is_some_and(|known| known <= often)
            {
                // From now on it's their word.
                self.for_me.remove(user);
                self.through.insert(user.clone(), by.clone());
            }
            let is_news = self.words.inside.get(user) > before.inside.get(user);
            let Some(by) = by.get(user) else {
                // Not if that was about an earlier time, and somebody else let them in again since. Nor if it's only what
                // this device said itself: of those whom the user let in once, its note doesn't say by whose word
                // they're back.
                if self.words.inside.get(user) == Some(often)
                    && (is_news || !self.by_themselves(user))
                {
                    self.through.remove(user);
                }
                continue;
            };
            // They were out, and are here by the word of others now. That this user had let them in once, or
            // came at their invitation, says nothing about that.
            if is_news && !before.has(user) {
                for all in [&mut self.mine, &mut self.hosts, &mut self.old] {
                    all.remove(user);
                }
            }
            if !self.words.has(user) {
                continue;
            }
            if is_news {
                self.through.insert(user.clone(), by.clone());
            } else if self.words.inside.get(user) == Some(often)
                && let Some(known) = self.through.get_mut(user)
            {
                // One more says so.
                for (one, name) in by {
                    if known.len() < MOST_WORDS || known.contains_key(one) {
                        known.insert(one.clone(), name.clone());
                    }
                }
            }
        }
        // The same if it comes only now that they had gone in between.
        for user in words.outside.keys() {
            let often = |words: &Words| words.outside.get(user).copied().unwrap_or(0);
            if often(&self.words) > often(&before)
                && self.words.has(user)
                && self.through.contains_key(user)
            {
                for all in [&mut self.mine, &mut self.hosts, &mut self.old] {
                    all.remove(user);
                }
            }
        }
    }

    /// Those who are in it only by the word of others.
    fn only_heard(&self) -> BTreeSet<OwnedUserId> {
        let all = self.through.keys().filter(|user| !self.by_themselves(user));
        all.cloned().collect()
    }

    /// Of somebody whom others let in who aren't known as the same any more, nobody could tell later whether
    /// they were who they seemed to be. So that isn't passed on. Says by whose word the rest is.
    fn without_doubt(&mut self, fine: &Fine) -> By {
        let mut heard = By::new();
        for user in self.only_heard() {
            let mut by = self.through[&user].clone();
            by.retain(|one, name| {
                let now = fine.get(&(one.clone(), name.clone()));
                // The others hear it by the key that they know, or will.
                now.inspect(|now| name.clone_from(now)).is_some()
            });
            if by.is_empty() {
                self.words.inside.remove(&user);
                self.words.at.remove(&user);
            } else {
                heard.insert(user, by);
            }
        }
        heard
    }

    /// As whom somebody knows the others, by their newest words. Apps from before gave these no number, and the server
    /// still has them: they don't take away what is known, whichever of them comes last.
    fn knows_as(&mut self, place: &str, mut who: Who, signer: String, number: u64, name: String) {
        // Whoever starts over begins anew.
        let before = self.who_from.get(place).filter(|(by, ..)| *by == signer);
        if let Some((_, known, _)) =
            before.filter(|(_, known, its)| (number, &name) < (*known, its))
        {
            if *known == 0 {
                // Nobody knows which of the two came first.
                who.retain(|user, _| self.words.inside.contains_key(user));
                let known = self.who.entry(place.to_owned()).or_default();
                for (user, name) in who {
                    known.entry(user).or_insert(name);
                }
            }
            return;
        }
        if number == 0 && (before.is_some() || !self.who_from.contains_key(place)) {
            let known = self.who.remove(place).unwrap_or_default().into_iter();
            // Not more than there are here, whoever makes them up.
            let known = known.filter(|(user, _)| self.words.inside.contains_key(user));
            for (user, name) in known {
                who.entry(user).or_insert(name);
            }
        }
        self.who.insert(place.to_owned(), who);
        let from = (signer, number, name);
        self.who_from.insert(place.to_owned(), from);
    }

    /// Somebody can name people who aren't there, and go or be taken out before they come. The server could
    /// bring them in much later, and nobody would be asked.
    ///
    /// They don't count as taken out, but as never named: the word of somebody who is still there can come later, and
    /// counts for as much as if it had come first.
    fn forget_who_never_came(&mut self, there: &BTreeSet<OwnedUserId>) {
        let words = &self.words;
        self.awaited
            .retain(|user| !there.contains(user) && words.has(user));
        let never_came = |(user, by): &(&OwnedUserId, &Who)| {
            self.words.has(user)
                && self.is_only_named(user, there)
                && !by.keys().any(|by| self.words.has(by))
        };
        let never_came = self.through.iter().filter(never_came);
        for user in never_came.map(|(user, _)| user.clone()).collect::<Vec<_>>() {
            self.words.inside.remove(&user);
            self.words.at.remove(&user);
            self.through.remove(&user);
        }
    }

    /// One of the user's own devices can be somebody else's by now. It could name people who aren't in a group, and
    /// the server could bring them in weeks later, long after the user has removed that device. So whoever isn't
    /// `there` while that one is removed is asked about like anybody else. That takes the whole list of who is there.
    fn forget_whom_nobody_saw(
        &mut self,
        there: &BTreeSet<OwnedUserId>,
        is_whole: bool,
        is_out: impl Fn(&str) -> bool,
    ) {
        for (user, named) in std::mem::take(&mut self.on_trust) {
            if self.mine.contains(&user) {
                continue;
            }
            let (is_there, is_out) = (there.contains(&user), is_out(&named.by));
            if is_there && !(is_out && named.missing) {
                continue;
            }
            if !is_whole && !is_there || !is_out {
                let missing = named.missing || is_whole;
                self.on_trust.insert(user, OnTrust { missing, ..named });
                continue;
            }
            self.words.inside.remove(&user);
            self.words.at.remove(&user);
            self.through.remove(&user);
            for all in [&mut self.hosts, &mut self.old, &mut self.awaited] {
                all.remove(&user);
            }
            // Others may have let them in too.
            self.read.clear();
        }
    }

    /// Another device of this user named these, as far as they aren't known from `before`.
    fn note_trust<'a>(
        &mut self,
        new: impl Iterator<Item = &'a OwnedUserId>,
        before: &Words,
        by: &str,
    ) {
        for user in new.filter(|user| !before.has(user)) {
            self.on_trust
                .entry(user.clone())
                .or_insert_with(|| OnTrust {
                    by: by.to_owned(),
                    missing: false,
                });
        }
    }

    /// Whether this person belongs here, without a look at who is there and who was removed.
    fn knows(&self, user: &UserId) -> bool {
        self.words.has(user) && !self.on_trust.get(user).is_some_and(|named| named.missing)
    }

    /// Others named this person, and they aren't in the group. This user has nothing to do with it.
    fn is_only_named(&self, user: &UserId, there: &BTreeSet<OwnedUserId>) -> bool {
        !there.contains(user)
            && self.through.contains_key(user)
            && !self.awaited.contains(user)
            && !self.by_themselves(user)
    }

    /// Only somebody who may not take people out said that this person is out. This user goes by it, and
    /// doesn't pass it on.
    fn is_unsure(&mut self, user: &UserId, before: u64) {
        if self
            .words
            .outside
            .get(user)
            .is_some_and(|now| *now > before)
        {
            self.out_unsure.entry(user.to_owned()).or_insert(before);
        }
    }

    /// Somebody else may take this person out and says so, or they go themselves, while this user is about to
    /// take them out. That stays right also if the server says no to this user.
    fn is_out_anyway(&mut self, user: &UserId, says_so: impl FnOnce(&mut Words)) {
        let Some((before, _)) = self.taking_out.get(user) else {
            return;
        };
        let mut words = self.words.clone();
        words.outside.insert(user.to_owned(), *before);
        says_so(&mut words);
        if !words.has(user) {
            self.taking_out.insert(user.to_owned(), (*before, true));
        }
    }

    /// Somebody who may take people out goes on saying that this one is out, long after somebody else let them in
    /// again. Whoever says so would have heard of that. Two who were taken out one after the other could do it with
    /// the server: the second one lets the first one in just before they go, and only some of the group hear of it.
    fn is_still_out(&mut self, user: &UserId, still: u64) {
        // Not if this user let them in. But if they're here by a newer word of others, that says nothing any more.
        if self.by_themselves(user) && !self.through.contains_key(user) {
            return;
        }
        let heard = still.saturating_sub(HEARD_BY_THEN);
        if self.words.at.get(user).copied().unwrap_or(0) <= heard {
            self.words.put_out(user);
        }
        // That word can come later than this one.
        self.words.went(user, heard);
    }

    /// Somebody who may says it too, unless that was about an earlier time.
    fn is_sure_if(&mut self, user: &UserId, says_so: impl FnOnce(&mut Words)) {
        let Some(before) = self.out_unsure.get(user) else {
            return;
        };
        let mut words = self.words.clone();
        words.outside.insert(user.to_owned(), *before);
        says_so(&mut words);
        // Only as often as that one says: what the other one said can be a number that nobody could ever follow.
        let sure = words.outside.get(user).copied().unwrap_or(0);
        if (self.words.outside.get(user)).is_none_or(|often| *often <= sure) {
            self.out_unsure.remove(user);
        } else {
            self.out_unsure.insert(user.to_owned(), sure);
        }
    }

    /// What this user says to the others, or to their own devices, leaves out what is only good enough for
    /// this one, and whoever was named and isn't `there`.
    fn is_sure(&mut self, there: Option<&BTreeSet<OwnedUserId>>) {
        if let Some(host) = self.invited_by.clone() {
            self.take_back_host(&host);
        }
        // Nobody has seen these yet. If this device passed them on, they'd come from it and not from the one that
        // named them, also once that one is removed.
        for user in self
            .on_trust
            .keys()
            .filter(|user| !self.mine.contains(*user))
        {
            self.words.inside.remove(user);
            self.words.at.remove(user);
            self.hosts.remove(user);
        }
        if let Some(there) = there {
            let named = self.words.inside.keys();
            let named =
                named.filter(|user| self.words.has(user) && self.is_only_named(user, there));
            for user in named.cloned().collect::<Vec<_>>() {
                self.words.inside.remove(&user);
                self.words.at.remove(&user);
            }
        }
        if self.named_unsure {
            self.named = None;
        }
        if self.pictured_unsure {
            self.pictured = None;
        }
        for (user, before) in std::mem::take(&mut self.out_unsure) {
            if !self.words.has(&user) {
                self.words.outside.insert(user, before);
            }
        }
        self.words.outside.retain(|_, often| *often > 0);
    }

    /// These weren't who they seemed to be here, so whoever is here only by their word isn't any more.
    /// What the others say is read once more. Returns whether anybody had believed them.
    fn unlearn(
        &mut self,
        wrong: &BTreeSet<OwnedUserId>,
        is_right: impl Fn(&UserId, &str) -> bool,
    ) -> bool {
        let is_said = |book: &Self, user: &OwnedUserId| {
            let is_said = |all: &BTreeMap<String, String>| all.contains_key(user.as_str());
            let was_heard = || book.through.values().any(|by| by.contains_key(user));
            is_said(&book.read) || is_said(&book.partly) || was_heard()
        };
        if !wrong.iter().any(|user| is_said(self, user)) {
            return false;
        }
        for by in self.through.values_mut() {
            by.retain(|one, name| !wrong.contains(one) || is_right(one, name));
        }
        // Two whom the same one brought in can each say that the other belongs there. So whoever stays has to be
        // there by somebody's word who stays, up to one whom the user knows without that.
        // Somebody of whom this device hasn't heard at all isn't one of those.
        let is_known = |user: &UserId| {
            let is_heard = !self.words.inside.contains_key(user) || self.through.contains_key(user);
            !is_heard || self.by_themselves(user)
        };
        let mut stays = BTreeSet::new();
        loop {
            let more = self.through.iter().filter(|(user, by)| {
                let mut by = by.keys();
                !stays.contains(*user) && by.any(|one| is_known(one) || stays.contains(one))
            });
            let more: Vec<_> = more.map(|(user, _)| user.clone()).collect();
            if more.is_empty() {
                break;
            }
            stays.extend(more);
        }
        let out = self.through.keys().filter(|user| !stays.contains(*user));
        for user in out.cloned().collect::<Vec<_>>() {
            let is_known = self.by_themselves(&user);
            self.through.remove(&user);
            if !is_known {
                self.words.inside.remove(&user);
                self.words.at.remove(&user);
            }
        }
        // They can have given it a name and a picture as well, also before this user gave it another one.
        if let Some(before) = &mut self.named_before {
            before.was = None;
        }
        if let Some(before) = &mut self.pictured_before {
            before.was = None;
        }
        if !self.named_here {
            self.named = None;
        }
        if !self.pictured_here {
            self.pictured = None;
        }
        self.read.clear();
        self.partly.clear();
        let is_own = |place: &String| place == NOTE || device_in(place).is_some();
        self.who.retain(|place, _| is_own(place));
        self.who_from.retain(|place, _| is_own(place));
        self.knew.clear();
        // The user's other devices may have forgotten the same, and hear all of it again.
        self.told = None;
        true
    }

    /// Whether this person's word counts when they say that somebody is out.
    ///
    /// Only the server says who may take people out. If it lies, a member who helps it can shut someone
    /// out, and nobody gets to read more by that. Whoever is out themselves has nothing more to say.
    async fn counts_who_is_out(&self, room: &Room, from: &UserId, user: &UserId) -> bool {
        from == room.own_user_id()
            || self.words.has(from)
                && (self.hosts.contains(from) || may_take_out(room, from, user).await)
    }
}

async fn may_take_out(room: &Room, from: &UserId, user: &UserId) -> bool {
    let levels = room.power_levels().await.ok();
    levels.is_some_and(|all| all.user_can_kick_user(from, user))
}

/// By the server's clock.
pub(crate) fn right_now() -> u64 {
    crate::clock::of_who_is_in()
}

impl Words {
    fn has(&self, user: &UserId) -> bool {
        let often = |all: &BTreeMap<_, u64>| all.get(user).copied().unwrap_or(0);
        often(&self.inside) > often(&self.outside)
    }

    /// They were here, and aren't any more.
    fn was_taken_out(&self, user: &UserId) -> bool {
        self.inside.contains_key(user) && !self.has(user)
    }

    fn most(&self, user: &UserId) -> u64 {
        let often = |all: &BTreeMap<_, u64>| all.get(user).copied().unwrap_or(0);
        often(&self.inside).max(often(&self.outside))
    }

    /// Whoever is invited isn't there. If they were before, the server says when they left, and this is
    /// right after that. This device knows the server's time only to about a second, and whoever says no
    /// right away has to count as out: so without that it's rather a little earlier than now.
    ///
    /// `heard` is how often others say that they came or went.
    fn let_in_again(&mut self, user: &UserId, left: Option<u64>, heard: u64) {
        let now = right_now();
        let after = left.map_or(0, |left| left.min(now + CLOCKS_DIFFER) + 1);
        // Whoever takes somebody out and lets them in again right away does that later all the same.
        let gone = self.gone.get(user).map_or(0, |gone| gone.saturating_add(1));
        let at = after.max(now.saturating_sub(UNSURE)).max(gone);
        let most = self.most(user);
        // More than MOST counts only here. Whoever made it so high gets no second question out of that.
        let often = most.max(heard.min(MOST)).saturating_add(1);
        self.inside.insert(user.to_owned(), often);
        self.at.insert(user.to_owned(), at);
    }

    fn let_in(&mut self, user: &UserId) {
        if !self.has(user) {
            self.let_in_again(user, None, 0);
        }
    }

    fn put_out(&mut self, user: &UserId) {
        if self.has(user) {
            self.outside.insert(user.to_owned(), self.inside[user]);
        }
    }

    /// They went then. Somebody can have let them in more often before that, and this device hears of it only
    /// later, or never, if the server holds it back.
    fn went(&mut self, user: &UserId, time: u64) {
        let gone = self.gone.entry(user.to_owned()).or_default();
        *gone = (*gone).max(time);
    }

    /// The same for someone who left at that time, if nobody let them in again since.
    fn left_at(&mut self, user: &UserId, time: u64) {
        if self.at.get(user).is_none_or(|at| *at <= time) {
            self.put_out(user);
        }
    }

    /// Whoever was let in so often was taken out after that.
    fn out_after(&mut self, user: &UserId, often: u64) {
        let known = self.outside.get(user).copied().unwrap_or(0);
        if often > known && often <= MOST {
            self.outside.insert(user.to_owned(), often);
        }
    }

    /// Whoever was let in most often counts, in whatever order the words come. So no number counts more or
    /// less because of what is known already: two devices would disagree for good.
    fn take_in(&mut self, other: &Self) {
        for (user, often) in other.inside.iter().filter(|(_, often)| **often <= MOST) {
            if *often > self.inside.get(user).copied().unwrap_or(0) {
                self.inside.insert(user.clone(), *often);
            }
            // The latest time counts, whichever word comes first. One without a time doesn't make the one that is
            // known go: all that was said of them before would count again.
            if let Some(at) = other.at.get(user) {
                let known = self.at.entry(user.clone()).or_default();
                *known = (*known).max(*at);
            }
        }
        for (user, often) in other.outside.iter().filter(|(_, often)| **often <= MOST) {
            if *often > self.outside.get(user).copied().unwrap_or(0) {
                self.outside.insert(user.clone(), *often);
            }
        }
        for (user, time) in &other.gone {
            self.went(user, *time);
        }
        // An old word that comes late: they went after it.
        for user in other.inside.keys().chain(other.gone.keys()) {
            let at = self.at.get(user).copied().unwrap_or(0);
            if self.gone.get(user).is_some_and(|gone| at <= *gone) {
                self.put_out(user);
            }
        }
    }

    /// So that it fits on the server, whoever wrote how much about whom: of those who are out, only as many
    /// as fit, `first` before the others.
    ///
    /// The signature alone takes 14 KB, and for each person in the group it's their address, the fingerprint of
    /// their keys, numbers, and what stands between them.
    fn that_fits(&mut self, first: &BTreeMap<OwnedUserId, Out>) {
        let inside = self.inside.keys().filter(|user| self.has(user));
        let taken: usize = inside.map(|user| user.as_str().len() + 75).sum();
        let mut out: Vec<_> = self
            .outside
            .keys()
            .filter(|user| !self.has(user))
            .cloned()
            .collect();
        // The newest ones: older words that still have them in are likely gone by now.
        let at = |user: &OwnedUserId| self.at.get(user).copied().unwrap_or(0);
        out.sort_by_key(|user| (!first.contains_key(user), u64::MAX - at(user)));
        let mut left = ABOUT_THOSE_OUT.min(FOR_ALL.saturating_sub(taken));
        for user in out {
            // The address, four numbers, and what stands between them.
            let takes = user.as_str().len() + 55;
            if takes > left {
                self.inside.remove(&user);
                self.outside.remove(&user);
            }
            left = left.saturating_sub(takes);
        }
        let (inside, outside) = (&self.inside, &self.outside);
        self.at
            .retain(|user, _| inside.contains_key(user) || outside.contains_key(user));
        self.gone.retain(|user, _| outside.contains_key(user));
    }

    /// What counts of these words when they're from this person. Nobody lets themselves in, or they
    /// would count as let in later than they were taken out. And nobody can say of somebody that they
    /// were let in tomorrow: until then they couldn't leave. That they left is said by the server, or by
    /// the word they send as they go: here it would still stand when somebody lets them in again.
    fn said_by(mut self, user: &UserId, now: u64) -> Self {
        self.inside.remove(user);
        self.outside.remove(user);
        self.gone.remove(user);
        // Only with the word that they're out, which the caller looks at. Alone it would count for everybody.
        let outside = &self.outside;
        self.gone.retain(|user, _| outside.contains_key(user));
        self.until(now)
    }

    /// Nothing in it happens later than now.
    fn until(mut self, now: u64) -> Self {
        for at in self.at.values_mut().chain(self.gone.values_mut()) {
            *at = (*at).min(now + CLOCKS_DIFFER);
        }
        self
    }

    /// Only those whom somebody let in until then. Says whether there were others.
    fn only_until(&mut self, time: u64) -> bool {
        let before = self.inside.len();
        let at = &self.at;
        self.inside
            .retain(|user, _| at.get(user).is_some_and(|at| *at <= time));
        self.inside.len() < before
    }

    fn covers(&self, other: &Self) -> bool {
        let covers = |mine: &BTreeMap<_, u64>, others: &BTreeMap<OwnedUserId, u64>| {
            // A number that nobody takes in is never known.
            let mut others = others.iter().filter(|(_, often)| **often <= MOST);
            others.all(|(user, often)| mine.get(user).is_some_and(|known| known >= often))
        };
        covers(&self.inside, &other.inside) && covers(&self.outside, &other.outside)
    }
}

impl Words {
    /// Whether it says of all who are out that they went then, or later.
    fn knows_when(&self, other: &Self) -> bool {
        let mut out = other.gone.iter();
        out.all(|(user, at)| {
            other.has(user)
                || !other.outside.contains_key(user)
                || self.gone.get(user).is_some_and(|known| known >= at)
        })
    }
}

/// Words and their signature, as they stand on the server.
#[derive(Clone, Deserialize)]
struct Signed {
    words: String,
    signature: String,
}

impl Signed {
    fn name(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.words.as_bytes());
        hash.update([0]);
        hash.update(self.signature.as_bytes());
        hash.finalize()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// What the user says, if it's really from them.
    async fn read(&self, room: &Room, user: &UserId) -> Option<Said> {
        let encryption = room.client().encryption();
        let mut theirs = encryption
            .are_words_of(user, room.room_id(), &self.words, &self.signature)
            .await;
        // Someone in a group is a stranger at first, and nobody has asked for their identity yet.
        if !theirs
            && matches!(encryption.get_user_identity(user).await, Ok(None))
            && crate::error::soon(encryption.request_user_identity(user))
                .await
                .is_ok()
        {
            theirs = encryption
                .are_words_of(user, room.room_id(), &self.words, &self.signature)
                .await;
        }
        if !theirs {
            return None;
        }
        serde_json::from_str(&self.words).ok()
    }
}

async fn load<T: Default + for<'a> Deserialize<'a>>(client: &Client, key: &[u8]) -> Result<T> {
    let saved = client.state_store().get_custom_value(key).await?;
    Ok(match saved {
        Some(saved) => serde_json::from_slice(&saved)?,
        None => T::default(),
    })
}

async fn save(client: &Client, key: &[u8], what: &impl Serialize) -> Result<()> {
    let what = serde_json::to_vec(what)?;
    client.state_store().set_custom_value(key, what).await?;
    Ok(())
}

fn key(room: &Room) -> Vec<u8> {
    key_of(room.room_id())
}

fn key_of(room: &RoomId) -> Vec<u8> {
    format!("{BOOK}{room}").into_bytes()
}

async fn change(room: &Room, change: impl FnOnce(&mut Book)) -> Result<Book> {
    change_at(&room.client(), room.room_id(), change).await
}

/// The chat may not be here yet.
impl Book {
    /// The user says that these belong here, on this device or on another one of theirs. If they had
    /// said themselves that they left, they can't do that again.
    fn settle(&mut self) {
        let words = &self.words;
        self.stay
            .extend(self.said_so.extract_if(.., |user| words.has(user)));
    }

    /// What another device of this user knows. That one can have been removed a moment ago, or its
    /// clock can be wrong, so a time to come counts from it as little as from others: a name from the
    /// year 3000 would stay for good. One that's here already goes too.
    fn hear(&mut self, known: Known, is_new: bool, now: u64, there: u64, by: &str) {
        let Known {
            mut said,
            hosts,
            old,
            out,
            refused,
        } = known;
        self.refuse(refused);
        self.refused
            .take_out_of(&mut said.named, &mut said.pictured);
        if is_new {
            self.old.extend(old);
        } else {
            said.words.inside.retain(|user, _| !old.contains(user));
        }
        said.without_nameless();
        let heard = said.heard.unwrap_or_default();
        // Of each of these it says all that it knows. Whom it names no more, it doesn't know any more.
        let place = place_of_device(by);
        let who = self.who.entry(place.clone()).or_default();
        who.retain(|user, _| {
            !said.words.inside.contains_key(user) && !said.words.outside.contains_key(user)
        });
        who.extend(said.who);
        if who.is_empty() {
            self.who.remove(&place);
        }
        let before = self.words.clone();
        self.take_in(&said.words.clone().until(now), &heard);
        self.hear_for_me(said.for_me, &before);
        self.settle();
        for out in out.into_iter().take(MOST_OUT) {
            let at = out.at.min(now);
            self.say_out_too(Out {
                at,
                still: None,
                ..out
            });
        }
        self.note_trust(said.words.inside.keys().chain(&hosts), &before, by);
        self.hosts.extend(hosts);
        let counts = |at: u64| at <= there + CLOCKS_DIFFER;
        if let Some(named) = said.named.filter(|one| counts(one.at) && one.is_fine()) {
            let known = self.named.as_ref();
            let is_news =
                known.is_none_or(|known| known.order() < named.order() || !counts(known.at));
            if is_news || self.named_unsure {
                self.named = Some(named);
                self.named_unsure = false;
                self.named_before = None;
            }
        }
        let pictured = said.pictured;
        if let Some(pictured) = pictured.filter(|one| counts(one.at) && one.picture.is_fine()) {
            let known = self.pictured.as_ref();
            let is_news =
                known.is_none_or(|known| known.order() < pictured.order() || !counts(known.at));
            if is_news || self.pictured_unsure {
                self.pictured = Some(pictured);
                self.pictured_unsure = false;
                self.pictured_before = None;
            }
        }
    }

    /// The names and the pictures from then don't count for anybody else. The one before is back, with its own time, or
    /// whatever somebody signed meanwhile.
    fn refuse(&mut self, refused: Refused) {
        if (self.named.as_ref()).is_some_and(|one| refused.named.contains(&one.at)) {
            let before = self.named_before.take();
            (self.named, self.named_unsure) =
                before.map_or((None, false), |one| (one.was, one.is_unsure));
            self.named_here = false;
            self.read.clear();
        }
        if (self.pictured.as_ref()).is_some_and(|one| refused.pictured.contains(&one.at)) {
            let before = self.pictured_before.take();
            (self.pictured, self.pictured_unsure) =
                before.map_or((None, false), |one| (one.was, one.is_unsure));
            self.pictured_here = false;
            self.read.clear();
        }
        self.refused.add(refused);
    }

    /// They belonged here only by an invitation that nobody signed.
    fn take_back_host(&mut self, host: &UserId) {
        self.words.inside.remove(host);
        self.words.at.remove(host);
        self.hosts.remove(host);
        self.invited_by = None;
    }

    /// Another device of this user says who belongs in the group. Whoever invited them counts only for one that knew
    /// nothing of it. The server can hide from a new device that its user is in there, and show an invitation.
    fn compare_hosts(&mut self, known: &mut Known, own: &UserId, is_new: bool) {
        let words = &known.said.words;
        if let Some(host) = self.invited_by.clone()
            && !words.has(&host)
            && (words.inside.keys()).any(|user| *user != host && *user != own && words.has(user))
        {
            self.take_back_host(&host);
        }
        if is_new {
            return;
        }
        for host in known.hosts.clone() {
            if known.said.words.has(&host) && self.knows_better_than(&host, own) {
                known.said.words.inside.remove(&host);
                known.said.words.at.remove(&host);
                known.hosts.remove(&host);
            }
        }
    }
}

async fn change_at(client: &Client, room: &RoomId, change: impl FnOnce(&mut Book)) -> Result<Book> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    let key = key_of(room);
    let before: Book = load(client, &key).await?;
    let mut book = before.clone();
    change(&mut book);
    if book != before {
        save(client, &key, &book).await?;
    }
    Ok(book)
}

/// Nothing is left of a chat that was deleted.
pub(crate) async fn forget(room: &Room) {
    let _ = room
        .client()
        .state_store()
        .remove_custom_value(&key(room))
        .await;
}

/// Before the first answer of the server. [`start`] can end in the middle, and go on at the next start. Chats that came
/// since aren't from before.
pub(crate) async fn note_what_it_starts_with(client: &Client) -> Result<()> {
    let store = client.state_store();
    let is_noted = store.get_custom_value(STARTS_WITH).await?.is_some();
    if is_noted || store.get_custom_value(STARTED).await?.is_some() {
        return Ok(());
    }
    let mut all = StartsWith::new();
    for room in client.joined_rooms() {
        // Who is in it as well. If this device doesn't know everyone, it has to ask the server.
        let there = match room.are_members_synced() {
            true => Some(here_by_now(&room).await?),
            false => None,
        };
        all.insert(room.room_id().to_owned(), there);
    }
    save(client, STARTS_WITH, &all).await
}

/// The chats that this device had before anyone signed whom they let in. Only once: the server could
/// say of any new chat that it's an old one.
pub(crate) async fn start(client: &Client) -> Result<()> {
    if client
        .state_store()
        .get_custom_value(STARTED)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let mut begins_with: StartsWith = match load(client, STARTS_WITH).await? {
        Noted::People(all) => all,
        Noted::Chats(all) => all.into_iter().map(|room| (room, None)).collect(),
    };
    for room in client.joined_rooms() {
        let Some(there) = begins_with.remove(room.room_id()) else {
            continue;
        };
        // Nobody noted yet whom a chat for two is with if nothing was written there from here. With a book it
        // would be a group from now on.
        if crate::rooms::note_if_for_two(&room).await? {
            start_timer(&room).await;
            continue;
        }
        // What another device noted counts more, if it turns out that it was one of the user's.
        let is_noted = own_note(&room).await?.is_some();
        // This can have failed at the first start, for example because the disk was full. What is known of a
        // group since then isn't from before.
        change(&room, |book| {
            if *book == Book::default() {
                book.from_before = true;
                match &there {
                    Some(there) if is_noted => book.were_here = there.clone(),
                    Some(there) => book.were_there(there.clone(), room.own_user_id()),
                    None => (),
                }
            }
        })
        .await?;
        start_timer(&room).await;
    }
    save(client, STARTED, &true).await?;
    client
        .state_store()
        .remove_custom_value(STARTS_WITH)
        .await?;
    Ok(())
}

/// An earlier version wrote down only the chats.
#[derive(Deserialize)]
#[serde(untagged)]
enum Noted {
    People(StartsWith),
    Chats(BTreeSet<OwnedRoomId>),
}

impl Default for Noted {
    fn default() -> Self {
        Self::People(StartsWith::new())
    }
}

type StartsWith = BTreeMap<OwnedRoomId, Option<Vec<(OwnedUserId, Option<u64>)>>>;

async fn start_timer(room: &Room) {
    if let Err(error) = crate::timer::start(room).await {
        tracing::warn!("How long messages stayed in a chat isn't known: {error}");
    }
}

/// The people in a group, as the server says, and since when.
async fn here_by_now(room: &Room) -> Result<Vec<(OwnedUserId, Option<u64>)>> {
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let all = there.iter();
    Ok(all
        .map(|one| (one.user_id().to_owned(), since(one)))
        .collect())
}

/// When the server says that they came, or left.
fn since(member: &RoomMember) -> Option<u64> {
    let time = member.event().origin_server_ts()?;
    Some(time.get().into())
}

/// When they left or were taken out. The server is asked, because the news of it may not be here yet.
async fn newest(room: &Room, user: &UserId) -> Option<u64> {
    let (what, time) = their_place(room, user).await?;
    ["leave", "ban"].contains(&what.as_str()).then_some(time)
}

pub(crate) async fn is_out(room: &Room, user: &UserId) -> bool {
    newest(room, user).await.is_some()
}

/// Whether they're in the chat or asked to come, by what the server says now.
pub(crate) async fn is_in(room: &Room, user: &UserId) -> bool {
    let place = their_place(room, user).await;
    place.is_some_and(|(what, _)| ["join", "invite"].contains(&what.as_str()))
}

/// Whether they were asked to come and haven't answered, by what the server says now.
pub(crate) async fn is_asked(room: &Room, user: &UserId) -> bool {
    let place = their_place(room, user).await;
    place.is_some_and(|(what, _)| what == "invite")
}

/// Whether they're in the chat, as the server says it now, and since when.
async fn their_place(room: &Room, user: &UserId) -> Option<(String, u64)> {
    let mut ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomMember,
        user.to_string(),
    );
    ask.format = get_state_event_for_key::v3::StateEventFormat::Event;
    let answer = crate::error::soon(room.client().send(ask)).await.ok()?;
    let event: Value = serde_json::from_str(answer.event_or_content.get()).ok()?;
    let what = event["content"]["membership"].as_str()?;
    Some((what.to_owned(), event["origin_server_ts"].as_u64()?))
}

/// Whether one of the others has let this user in after that, and they came. Either alone isn't enough: everybody in the
/// chat can say the one, and the server the other. Who only has a new name looks as if they had just come.
pub(crate) async fn was_let_in_since(room: &Room, at: u64) -> Result<bool> {
    learn(room).await?;
    let own = room.own_user_id();
    if let_in_at(room, own).await? <= at {
        return Ok(false);
    }
    let (what, since) = their_place(room, own)
        .await
        .ok_or_else(|| Error::new("offline", "The server can’t be reached."))?;
    // The times are the server's, and known here to about a second.
    Ok(what == "join" && since > at.saturating_add(10_000))
}

/// The same for somebody who was here before. Everybody who came after that for the first time was let in since then,
/// too, and they were never out: what they know of the chat is what the others know.
pub(crate) async fn was_asked_back_since(room: &Room, at: u64) -> Result<bool> {
    let is_let_in = was_let_in_since(room, at).await?;
    let book = load::<Book>(&room.client(), &key(room)).await?;
    let often = book.words.inside.get(room.own_user_id());
    Ok(is_let_in && often.is_some_and(|often| *often > 1))
}

/// Not later than now, though this device knows the server's time only to about a second. Otherwise
/// somebody who is let in again right away would seem to have left after that.
async fn about_now(room: &Room, user: &UserId) -> u64 {
    let now = right_now().saturating_sub(UNSURE);
    now.max(let_in_at(room, user).await.unwrap_or(0))
}

pub(crate) async fn let_in_at(room: &Room, user: &UserId) -> Result<u64> {
    Ok(all_let_in_at(room).await?.get(user).copied().unwrap_or(0))
}

/// Whether somebody was let into this group after that, and came after it. Let in alone could be the word of somebody's
/// app that was behind, and the server alone says only when they came.
pub(crate) async fn has_somebody_joined_since(
    room: &Room,
    then: u64,
    for_sure: bool,
) -> Result<bool> {
    let let_in = all_let_in_at(room).await?;
    let differ = if for_sure { UNSURE } else { CLOCKS_DIFFER };
    let later = |at: u64| at > then.saturating_add(differ);
    for (user, at) in let_in {
        if !later(at) || user == room.own_user_id() {
            continue;
        }
        let member = room.get_member_no_sync(&user).await?;
        let is_here = member.filter(|one| {
            [MembershipState::Join, MembershipState::Invite].contains(one.membership())
        });
        if is_here.as_ref().and_then(since).is_some_and(later) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// If that can't be read, it isn't said that nobody was: messages would go to somebody who joined since, and a chat that
/// the user is back in would be deleted.
pub(crate) async fn all_let_in_at(room: &Room) -> Result<BTreeMap<OwnedUserId, u64>> {
    let (client, key) = (room.client(), key(room));
    let book = crate::error::patiently(|| load::<Book>(&client, &key)).await?;
    Ok(book.words.at)
}

/// When this user took them out. The server has just written it down, and whoever lets them in again
/// goes by that too. It can't be before they were let in, whatever the server says.
///
/// Nor can it be before the user took them out. The server could keep it to itself that somebody let them in
/// before that. And if it doesn't say when, somebody may have let them in again meanwhile.
async fn when_they_went(room: &Room, user: &UserId, out: Option<u64>) -> u64 {
    let out = match out {
        Some(at) => at,
        None => about_now(room, user).await,
    };
    match newest(room, user).await {
        Some(time) => time.min(right_now() + CLOCKS_DIFFER).max(out),
        None => out,
    }
}

/// This user wants these people in the chat.
///
/// First the server is asked what the others said. If somebody came and went more often than this device
/// has heard so far, its word would be an old one for everybody else.
pub(crate) async fn let_in(room: &Room, people: &[OwnedUserId]) -> Result<()> {
    let known: Book = load(&room.client(), &key(room)).await?;
    let mut often = BTreeMap::new();
    // A group that's just being made has nobody who could have said anything.
    if known != Book::default() {
        let heard = async {
            let said = ask_for_words(room, people).await?.unwrap_or_default();
            often = how_often(room, people, &said).await?;
            learn_from(room, said, None).await
        };
        if let Err(error) = heard.await {
            tracing::warn!("What the others said about a chat can't be read now: {error}");
        }
    }
    note_let_in(room, people, &often).await
}

/// How often these people came or went, by what anybody signed, also those who are out. Whoever uses a
/// number that was used before lets nobody in. Nothing else of what they say counts.
async fn how_often(
    room: &Room,
    people: &[OwnedUserId],
    said: &BTreeMap<OwnedUserId, Signed>,
) -> Result<BTreeMap<OwnedUserId, u64>> {
    let mut often = BTreeMap::new();
    let own = room.own_user_id();
    let book: Book = load(&room.client(), &key(room)).await?;
    let is_any_out = crate::devices::is_any_out(&room.client()).await?;
    if !room.are_members_synced() {
        let _ = crate::error::soon(room.sync_members()).await;
    }
    let seen = everyone_seen(room).await?;
    let mut all = all_words(room).await?;
    all.extend(said.clone());
    for (user, signed) in all {
        // Nobody says it of themselves, and whoever isn't in the group says nothing.
        if user != own && !book.words.has(&user) || user == own && is_any_out {
            continue;
        }
        let about = |said: &Said| people.iter().any(|one| *one != user && said.most(one) > 0);
        if !serde_json::from_str::<Said>(&signed.words).is_ok_and(|said| about(&said)) {
            continue;
        }
        let Some(said) = signed.read(room, &user).await else {
            continue;
        };
        for one in people.iter().filter(|one| **one != user) {
            // Whoever was never here can't have been let in before. With a high number a member could have it
            // that nobody ever counts as let in.
            let number = if user == own || seen.contains(one) {
                said.most(one)
            } else if may_take_out(room, &user, one).await {
                said.words.outside.get(one).copied().unwrap_or(0)
            } else {
                0
            };
            let most: &mut u64 = often.entry(one.clone()).or_default();
            *most = number.max(*most);
        }
    }
    Ok(often)
}

async fn note_let_in(
    room: &Room,
    people: &[OwnedUserId],
    often: &BTreeMap<OwnedUserId, u64>,
) -> Result<()> {
    let known: Book = load(&room.client(), &key(room)).await?;
    let mut left = BTreeMap::new();
    for user in people.iter().filter(|user| known.words.most(user) > 0) {
        left.extend(newest(room, user).await.map(|time| (user, time)));
    }
    change(room, |book| {
        for user in people {
            let left = left.get(user).copied();
            let heard = often.get(user).copied().unwrap_or(0);
            book.words.let_in_again(user, left, heard);
            book.out_unsure.remove(user);
            book.mine.insert(user.clone());
            book.for_me.remove(user);
            book.through.remove(user);
            book.late.remove(user);
        }
    })
    .await?;
    user_acts(room);
    Ok(())
}

/// When somebody pressed “Save”, and what was the newest by then. On a slow line the server's answer comes much later, and
/// another device can have given the group another name meanwhile.
pub(crate) struct Press {
    at: u64,
    named: u64,
    pictured: u64,
}

pub(crate) async fn press(room: &Room) -> Press {
    let book: Book = load(&room.client(), &key(room)).await.unwrap_or_default();
    Press {
        at: to_sign(),
        named: book.named.map_or(0, |named| named.at),
        pictured: book.pictured.map_or(0, |known| known.at),
    }
}

/// This user gave the group its name. `is_there` says whether the server has it.
pub(crate) async fn call_it(room: &Room, name: &str, is_there: bool, press: &Press) -> Result<()> {
    change(room, |book| {
        let last = book.named.as_ref().map_or(0, |named| named.at);
        if last > press.at && last != press.named && !is_to_come(last) {
            return;
        }
        if is_there {
            book.named_before = None;
        } else {
            let (now, at) = (book.named.as_ref(), book.named.as_ref().map(|one| one.at));
            Earlier::note(&mut book.named_before, now, at, book.named_unsure);
        }
        let last = if is_to_come(last) { 0 } else { last };
        book.named = Some(Named {
            name: name.trim().chars().take(LONGEST_NAME).collect(),
            at: press.at.max(last.saturating_add(1)),
        });
        book.named_here = true;
        book.named_unsure = false;
    })
    .await?;
    user_acts(room);
    Ok(())
}

/// Whether this user gave the group its name at the server after the one that is known here.
pub(crate) async fn was_named_later(room: &Room) -> bool {
    use matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedState::Sync;
    let book = load::<Book>(&room.client(), &key(room)).await;
    let known = book.ok().and_then(|book| book.named);
    let known = known.map_or(0, |named| named.at);
    let there = room.get_state_event(StateEventType::RoomName, "").await;
    let Ok(Some(Sync(there))) = there else {
        return false;
    };
    let at = there.get_field::<u64>("origin_server_ts").ok().flatten();
    let by = there.get_field::<OwnedUserId>("sender").ok().flatten();
    at.is_some_and(|at| at > known.saturating_add(CLOCKS_DIFFER))
        && by.is_some_and(|by| by == *room.own_user_id())
}

/// What the group is called, if somebody in it signed that.
pub(crate) async fn name(room: &Room) -> Option<String> {
    let book: Book = load(&room.client(), &key(room)).await.ok()?;
    Some(book.named?.name).filter(|name| !name.is_empty())
}

/// This user gave the group its picture, or took it away.
pub(crate) async fn picture_it(
    room: &Room,
    picture: Picture,
    is_there: bool,
    press: &Press,
) -> Result<()> {
    change(room, |book| {
        let last = book.pictured.as_ref().map_or(0, |known| known.at);
        if last > press.at && last != press.pictured && !is_to_come(last) {
            return;
        }
        if is_there {
            book.pictured_before = None;
        } else {
            let (now, at) = (
                book.pictured.as_ref(),
                book.pictured.as_ref().map(|one| one.at),
            );
            Earlier::note(&mut book.pictured_before, now, at, book.pictured_unsure);
        }
        let last = if is_to_come(last) { 0 } else { last };
        let at = press.at.max(last.saturating_add(1));
        book.pictured = Some(Pictured { picture, at });
        book.pictured_here = true;
        book.pictured_unsure = false;
    })
    .await?;
    user_acts(room);
    Ok(())
}

/// By then the news after a break are there.
pub(crate) const NEWS: Duration = Duration::from_secs(3);

/// What of a group this user changed, and the server didn't have it yet when this device last heard.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Look {
    Name,
    Picture,
}

impl Look {
    fn what(self) -> StateEventType {
        match self {
            Self::Name => StateEventType::RoomName,
            Self::Picture => StateEventType::RoomAvatar,
        }
    }
}

pub(crate) async fn is_waiting(room: &Room, look: Look) -> bool {
    let book: Result<Book> = load(&room.client(), &key(room)).await;
    book.is_ok_and(|book| match look {
        Look::Name => book.named_before.is_some(),
        Look::Picture => book.pictured_before.is_some(),
    })
}

/// The name, or the address of the picture, that somebody signed.
pub(crate) async fn says(room: &Room, look: Look) -> Option<String> {
    let book: Book = load(&room.client(), &key(room)).await.ok()?;
    book.says(look)
}

/// The server has it now, or the same one from somebody else. `says` is the name, or the address of the picture.
pub(crate) async fn is_there(room: &Room, look: Look, says: Option<&str>) -> Result<()> {
    change(room, |book| {
        if book.says(look).as_deref() == says {
            match look {
                Look::Name => book.named_before = None,
                Look::Picture => book.pictured_before = None,
            }
        }
    })
    .await
    .map(drop)
}

/// The server didn't take a name or a picture that this user gave the group, because they aren't an admin any more, and
/// the others don't count it either. So the one before is back, and not what the server shows: nobody has signed that.
///
/// Returns nothing if another one counts by now, and false if this device still takes the user for an admin.
pub(crate) async fn not_taken(
    room: &Room,
    look: Look,
    refused: Option<&str>,
) -> Result<Option<bool>> {
    let own = room.own_user_id();
    let may = may_set(room, own, look.what()).await;
    if !may {
        // Only the answer got lost. Or those who are in the group read it while this user was still an admin.
        let book: Book = load(&room.client(), &key(room)).await?;
        let (says, at) = (refused.unwrap_or_default(), book.time_of(look));
        if may_have_set(room, own, look.what(), says, at.unwrap_or_default()).await
            || was_read_in_time(room, look, at).await
        {
            is_there(room, look, refused).await?;
            return Ok(None);
        }
    }
    let mut is_done = None;
    change(room, |book| {
        let is_waiting = match look {
            Look::Name => book.named_before.is_some(),
            Look::Picture => book.pictured_before.is_some(),
        };
        if !is_waiting || book.says(look).as_deref() != refused {
            return;
        }
        is_done = Some(!may);
        if may {
            return;
        }
        let waited = match look {
            Look::Name => book.named_before.as_ref().map(|one| one.waited.clone()),
            Look::Picture => book.pictured_before.as_ref().map(|one| one.waited.clone()),
        };
        let waited = waited.unwrap_or_default().into_iter();
        let waited = waited.chain(book.time_of(look)).collect();
        let mut all = Refused::default();
        match look {
            Look::Name => all.named = waited,
            Look::Picture => all.pictured = waited,
        }
        book.refuse(all);
    })
    .await?;
    if is_done == Some(true) {
        // Somebody can have signed a newer one than that meanwhile.
        if let Err(error) = learn(room).await {
            tracing::info!("What others said about a group is looked at later: {error}");
        }
    }
    Ok(is_done)
}

/// Whether this user signed it for the group before somebody took the role away, by the server's clock. Whoever has
/// read it by then goes on with it, and signs it once more if nobody else can.
async fn was_read_in_time(room: &Room, look: Look, at: Option<u64>) -> bool {
    let find = async |what: StateEventType, key: &str| {
        let event = room.get_state_event(what, key).await.ok()??;
        let RawAnySyncOrStrippedState::Sync(event) = event else {
            return None;
        };
        event.deserialize_as_unchecked::<Value>().ok()
    };
    let own = room.own_user_id();
    let (Some(words), Some(levels)) = (
        find(StateEventType::from(PEOPLE), own.as_str()).await,
        find(StateEventType::RoomPowerLevels, "").await,
    ) else {
        return false;
    };
    let when = |event: &Value| event["origin_server_ts"].as_u64();
    let Ok(signed) = serde_json::from_value::<Signed>(words["content"].clone()) else {
        return false;
    };
    let said = signed.read(room, own).await.unwrap_or_default();
    let said = match look {
        Look::Name => said.named.map(|one| one.at),
        Look::Picture => said.pictured.map(|one| one.at),
    };
    at.is_some() && said == at && when(&words) < when(&levels)
}

impl Book {
    fn time_of(&self, look: Look) -> Option<u64> {
        match look {
            Look::Name => self.named.as_ref().map(|one| one.at),
            Look::Picture => self.pictured.as_ref().map(|one| one.at),
        }
    }

    fn says(&self, look: Look) -> Option<String> {
        match look {
            Look::Name => self.named.as_ref().map(|one| one.name.clone()),
            Look::Picture => self.pictured.as_ref()?.picture.clone().address(),
        }
    }
}

/// What the group looks like, if somebody in it signed that, or else as the server says.
pub(crate) async fn picture(room: &Room, server: Option<String>) -> Option<String> {
    let book: Book = load(&room.client(), &key(room)).await.unwrap_or_default();
    let Some(Pictured { picture, .. }) = book.pictured else {
        return server;
    };
    crate::names::lies_there(room.own_user_id(), room.room_id(), &picture);
    picture.address()
}

/// Whether this member may give the group a name or a picture, as far as that's known.
pub(crate) async fn may_set(room: &Room, user: &UserId, what: StateEventType) -> bool {
    let levels = room.power_levels().await.ok();
    levels.is_none_or(|levels| levels.user_can_send_state(user, what))
}

/// The same, or the name or picture that the server shows now is theirs and the same one. Whoever gave it can have
/// stopped being an admin since, while this device was away.
async fn may_have_set(
    room: &Room,
    user: &UserId,
    what: StateEventType,
    says: &str,
    at: u64,
) -> bool {
    if may_set(room, user, what.clone()).await {
        return true;
    }
    let field = match what {
        StateEventType::RoomName => "name",
        _ => "url",
    };
    let there = room.get_state_event(what, "").await.ok().flatten();
    let Some(RawAnySyncOrStrippedState::Sync(there)) = there else {
        return false;
    };
    let there = there.deserialize_as_unchecked().unwrap_or_default();
    is_theirs(&there, user, field, says, at)
}

fn is_theirs(there: &Value, user: &UserId, field: &str, says: &str, at: u64) -> bool {
    // What they sign later, they sign without being an admin.
    let until = there["origin_server_ts"].as_u64().unwrap_or(0) + CLOCKS_DIFFER;
    let shows = there["content"][field].as_str().unwrap_or_default();
    there["sender"] == user.as_str() && shows.trim() == says && at <= until
}

/// This user took them out.
///
/// Returns what [`take_back`] needs if the server doesn't do it.
pub(crate) async fn put_out(room: &Room, user: &UserId) -> Result<Before> {
    let at = about_now(room, user).await;
    let there = room.get_member_no_sync(user).await?;
    let came = there.as_ref().and_then(since);
    let mut before = Before::default();
    change(room, |book| {
        before = Before {
            outside: book.words.outside.get(user).copied(),
            out_here: book.out_here.get(user).cloned(),
            unsure: book.out_unsure.remove(user),
            gone: book.words.gone.get(user).copied(),
            partly: None,
        };
        let often = book.words.inside.get(user).copied();
        let often = often.filter(|_| book.words.has(user));
        if book.words.has(user) {
            let gone = before.outside.unwrap_or(0);
            book.taking_out.insert(user.to_owned(), (gone, false));
        }
        book.words.put_out(user);
        book.words.went(user, at);
        // Or they and the server could still bring in whomever they like.
        before.partly = book.partly.remove(user.as_str());
        let user = user.to_owned();
        book.half_out.insert(user.clone(), came);
        let out = Out {
            user: user.clone(),
            at,
            often,
            still: None,
        };
        book.out_by_hand.insert(user.clone());
        book.out_here.insert(user, out);
        book.only_newest_out();
    })
    .await?;
    user_acts(room);
    Ok(before)
}

/// The server is being asked to take somebody out. For a moment the others hear nothing of it, because it can still
/// say no. One that holds its answer back doesn't keep it from them for long.
pub(crate) struct Asking(u64);

/// Whom, and since when.
type Asked = (u64, OwnedUserId, OwnedRoomId, OwnedUserId, Instant);
static ASKING: std::sync::Mutex<Vec<Asked>> = std::sync::Mutex::new(Vec::new());

impl Asking {
    /// Not while an earlier try for the same person still waits for its answer: a late no to that would
    /// take back what a yes to this one has done. Returns whether there was one.
    pub(crate) async fn begin(room: &Room, user: &UserId) -> (Self, bool) {
        static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let (own, id) = (room.own_user_id().to_owned(), room.room_id().to_owned());
        let mut waited = false;
        loop {
            {
                let mut all = ASKING.lock().expect("not poisoned");
                let is_same = |one: &Asked| one.1 == own && one.2 == id && one.3 == user;
                if !all.iter().any(is_same) {
                    all.push((number, own, id, user.to_owned(), Instant::now()));
                    return (Self(number), waited);
                }
            }
            waited = true;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    fn all_in(room: &Room) -> Vec<OwnedUserId> {
        let all = ASKING.lock().expect("not poisoned");
        let here = all.iter().filter(|(_, own, id, _, since)| {
            own == room.own_user_id() && id == room.room_id() && since.elapsed() < ON_ITS_WAY
        });
        here.map(|(_, _, _, user, _)| user.clone()).collect()
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut all = ASKING.lock().expect("not poisoned");
        all.retain(|one| one.0 != self.0);
    }
}

/// How it stood about somebody before they were put out.
#[derive(Default)]
pub(crate) struct Before {
    outside: Option<u64>,
    out_here: Option<Out>,
    unsure: Option<u64>,
    gone: Option<u64>,
    partly: Option<String>,
}

/// The server says no: this user isn't an admin any more, for example.
pub(crate) async fn take_back(room: &Room, user: &UserId, before: Before) -> Result<()> {
    change(room, |book| {
        let is_out_anyway = book.taking_out.remove(user).is_some_and(|(_, said)| said);
        book.half_out.remove(user);
        match before.outside {
            _ if is_out_anyway => None,
            Some(often) => book.words.outside.insert(user.to_owned(), often),
            None => book.words.outside.remove(user),
        };
        match before.gone {
            _ if is_out_anyway => None,
            Some(gone) => book.words.gone.insert(user.to_owned(), gone),
            None => book.words.gone.remove(user),
        };
        match before.out_here {
            Some(out) => book.out_here.insert(user.to_owned(), out),
            None => book.out_here.remove(user),
        };
        if let Some(partly) = before.partly.filter(|_| !is_out_anyway) {
            book.partly.entry(user.to_string()).or_insert(partly);
        }
        if let Some(unsure) = before.unsure.filter(|_| !is_out_anyway) {
            book.out_unsure.insert(user.to_owned(), unsure);
        }
    })
    .await?;
    Ok(())
}

/// They were let in, and there was no connection to tell the others, so they weren't invited either.
pub(crate) async fn nobody_asked(room: &Room, user: &UserId) -> Result<()> {
    if everyone_there(room).await?.contains(user) {
        return Ok(());
    }
    change(room, |book| {
        if book.mine.remove(user) {
            book.words.put_out(user);
            book.not_come.insert(user.to_owned());
        }
    })
    .await?;
    Ok(())
}

/// They were let in and then couldn't be invited. The others heard of it, and the server could bring them in
/// at any time without anybody being asked.
pub(crate) async fn nobody_came(room: &Room, user: &UserId) -> bool {
    let is_there = match their_place(room, user).await {
        Some((what, _)) => ["join", "invite"].contains(&what.as_str()),
        // No answer says nothing. Another admin can have added them.
        None => {
            let here = room.get_member_no_sync(user).await;
            here.is_ok_and(|here| here.is_some_and(|here| THERE.contains(here.membership())))
        }
    };
    if is_there {
        return true;
    }
    let noted = change(room, |book| {
        if book.mine.remove(user) {
            book.words.put_out(user);
            book.not_come.insert(user.to_owned());
        }
    });
    if let Err(error) = noted.await {
        tracing::warn!("Somebody who couldn't be invited still counts as let in: {error}");
        return false;
    }
    if let Err(error) = tell(room).await {
        tracing::info!("The others hear later that somebody wasn't invited: {error}");
    }
    false
}

/// Whom this user took out lately. Each message says it: the server can keep one of them to itself, but
/// then the next one says that it's missing.
pub(crate) async fn who_is_out(room: &Room) -> Vec<Out> {
    let asking = Asking::all_in(room);
    let mut all = everyone_out(room).await;
    all.retain(|out| !asking.contains(&out.user));
    all
}

async fn everyone_out(room: &Room) -> Vec<Out> {
    let Ok(book) = load::<Book>(&room.client(), &key(room)).await else {
        return Vec::new();
    };
    let heard = heard_until(&room.client());
    let mut all = Vec::new();
    for mut out in book.out_to_say(right_now()) {
        // A stolen device could have put that there, and each message would be a goodbye.
        if out.user == room.own_user_id() {
            continue;
        }
        // The server says that they're here again. Who let them in can be among what this device hasn't got yet.
        let is_here = room.get_member_no_sync(&out.user).await;
        let is_here =
            is_here.map(|here| here.is_some_and(|here| THERE.contains(here.membership())));
        // After a break the list can be an old one, in which somebody who is back is still gone.
        out.still = heard.filter(|_| room.are_members_synced() && !is_here.unwrap_or(true));
        all.push(out);
    }
    all
}

const THERE: [MembershipState; 2] = [MembershipState::Join, MembershipState::Invite];

/// Until when this device has heard of everything in its chats, by the server's clock.
fn heard_until(client: &Client) -> Option<u64> {
    let until = client.heard_everything_until()?;
    // Not to the second, or every message of a month would be another word.
    Some(until - until % HEARD_BY_THEN)
}

/// As long as this is there, the user is taking somebody out.
pub(crate) struct Going(std::sync::Weak<Active>, (OwnedRoomId, OwnedUserId));

impl Going {
    pub(crate) fn begin(active: &Arc<Active>, room: &Room, user: &UserId) -> Self {
        let place = (room.room_id().to_owned(), user.to_owned());
        let mut all = active.taking_out.lock().expect("not poisoned");
        all.push(place.clone());
        Self(Arc::downgrade(active), place)
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        if let Some(active) = self.0.upgrade() {
            let mut all = active.taking_out.lock().expect("not poisoned");
            // Somebody else's try, or a later one of the same person, goes on.
            if let Some(at) = all.iter().position(|one| *one == self.1) {
                all.swap_remove(at);
            }
        }
    }
}

/// The app was closed, or the line was gone, while the user took somebody out. They said it, so it's done now.
async fn finish_taking_out(active: &Arc<Active>, room: &Room) -> Result<()> {
    let client = room.client();
    let half: Book = load(&client, &key(room)).await?;
    if half.half_out.is_empty() {
        return Ok(());
    }
    // Somebody can have let them in again since, here or elsewhere.
    learn(room).await?;
    for (user, came) in half.half_out {
        let place = (room.room_id().to_owned(), user.clone());
        if active
            .taking_out
            .lock()
            .expect("not poisoned")
            .contains(&place)
        {
            continue;
        }
        let Some((what, since)) = their_place(room, &user).await else {
            return Err(Error::new("offline", "The server can’t be reached."));
        };
        let is_there = !["leave", "ban"].contains(&what.as_str());
        let book: Book = load(&client, &key(room)).await?;
        let went = book.out_here.get(&user).map_or(0, |out| out.at);
        // They went and came again, or only have a new name since. Without the time from then, only somebody who
        // came later did so for sure.
        let is_new = came.map_or(since > went, |came| since != came);
        let book = if is_there && is_new && !book.words.has(&user) {
            // Whoever let them in again says so.
            let Some(said) = ask_for_words(room, std::slice::from_ref(&user)).await? else {
                return Err(Error::new("offline", "The server can’t be reached."));
            };
            // This user did, on another device. Their own words in the group bring in nobody here, but it's reason
            // enough not to take that person out. If nothing else is heard of it, the user is asked.
            let own = room.own_user_id();
            if let Some(signed) = said.get(own)
                && let Some(mine) = signed.read(room, own).await
                && mine.words.has(&user)
                && mine.words.most(&user) > book.words.most(&user)
                // Not an older one, and not one of a device that was removed.
                && mine.words.at.get(&user).is_some_and(|at| *at > went)
                && !crate::devices::is_any_out(&client).await?
            {
                change(room, |book| {
                    book.half_out.remove(&user);
                })
                .await?;
                continue;
            }
            learn_from(room, said, None).await?
        } else {
            book
        };
        if book.words.has(&user) {
            change(room, |book| {
                book.half_out.remove(&user);
            })
            .await?;
            continue;
        }
        tracing::warn!("Somebody was about to be taken out of a chat, and it wasn't finished");
        let going = Going::begin(active, room, &user);
        if is_there {
            let removed = room.kick_user(&user, None).await.map_err(Error::from);
            // This user may not do that any more. Whoever is there is a stranger all the same, and the others
            // hear of it. Anything else is tried again.
            if let Err(error) = removed
                && !["forbidden", "not_found"].contains(&error.code)
                && !is_out(room, &user).await
            {
                return Err(error);
            }
            room.mark_members_missing();
        }
        let room = room.clone();
        active.spawn(async move {
            let _going = going;
            tell_who_was_taken_out(&room, &user, true).await;
        });
    }
    Ok(())
}

/// This user took somebody out a moment ago, and everybody has to hear of it. If it isn't sure yet that
/// they're out, that's looked at again later.
pub(crate) async fn tell_who_was_taken_out(room: &Room, user: &UserId, is_out: bool) {
    let heard = AtomicBool::default();
    let book = load::<Book>(&room.client(), &key(room)).await;
    let out = book.ok().and_then(|book| Some(book.out_here.get(user)?.at));
    let at = when_they_went(room, user, out).await;
    let noted = change(room, |book| {
        if let Some(out) = book.out_here.get_mut(user) {
            out.at = at;
            book.words.went(user, at);
        }
    });
    let out = match noted.await {
        Ok(book) => book.out_here.get(user).cloned(),
        Err(error) => {
            tracing::warn!("It isn't noted when somebody went: {error}");
            None
        }
    };
    let out = out.unwrap_or_else(|| Out {
        user: user.to_owned(),
        at,
        often: None,
        still: None,
    });
    let is_over = tokio::sync::Notify::new();
    let telling = async {
        tell_who_is_out(room, out, Vec::new(), &heard).await;
        is_over.notify_one();
    };
    // One device that can't be reached is tried for minutes, and the app can be closed meanwhile. It's done
    // as soon as anybody has heard.
    let noting = async {
        while !heard.load(Ordering::Relaxed) {
            let pause = tokio::time::timeout(Duration::from_millis(500), is_over.notified());
            if pause.await.is_ok() {
                break;
            }
        }
        let nobody_else = is_for_two(room).await;
        if is_out && (heard.load(Ordering::Relaxed) || nobody_else) {
            let done = change(room, |book| {
                book.half_out.remove(user);
            });
            if let Err(error) = done.await {
                tracing::warn!("The others hear once more that somebody is out: {error}");
            }
        }
    };
    // Both go on together. One that waits half done while the other works can hold what that one needs
    // from the store, and then nothing in this account goes on ever again.
    tokio::join!(telling, noting);
}

/// This user goes.
///
/// `heard` says whether that got out.
pub(crate) async fn tell_that_we_go(room: &Room, heard: &AtomicBool) {
    let user = room.own_user_id().to_owned();
    let at = about_now(room, &user).await;
    let often = None;
    // Nobody listens any more to somebody who is gone, and the news about these can come after that.
    let others = everyone_out(room).await;
    let out = Out {
        user,
        at,
        often,
        still: None,
    };
    tell_who_is_out(room, out, others, heard).await;
}

/// If that can't be read right now it's no: only the server would say so.
async fn is_for_two(room: &Room) -> bool {
    let with = rooms::with_whom(room).await;
    with.is_ok_and(|with| with.is_some())
}

/// Tell the others, encrypted, that somebody is out of the group. The server could keep it to itself
/// that they left, and then everyone else would go on sending them keys.
///
/// This can go out after somebody has let them in again.
///
/// If the server shows them to this device too, nothing is sent to the chat, because they'd get the key.
/// So it also goes to each device of the others.
async fn tell_who_is_out(room: &Room, out: Out, others: Vec<Out>, heard: &AtomicBool) {
    if is_for_two(room).await {
        return;
    }
    let to_the_chat = async {
        let mut content = json!(out);
        if !others.is_empty() {
            content["others"] = json!(others);
        }
        let told = room.send_raw(OUT, content);
        match crate::error::soon(told).await {
            Ok(_) => heard.store(true, Ordering::Relaxed),
            Err(error) => tracing::warn!("The chat doesn't say that someone is out: {error}"),
        }
    };
    let to_each = async {
        let mut devices = match devices_of_the_others(room, &out.user).await {
            Ok(devices) => devices,
            Err(error) => {
                tracing::warn!("Nobody was told directly that someone is out: {error}");
                return;
            }
        };
        let direct = Direct {
            room: room.room_id().to_owned(),
            out: out.clone(),
            others: others.clone(),
        };
        let Ok(content) = Raw::new(&direct) else {
            return;
        };
        let content = content.cast_unchecked();
        for wait in [0, 5, 30, 120] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let encryption = room.client().encryption();
            let before = devices.len();
            crate::calls::send_to(&encryption, OUT, &content, &mut devices).await;
            if devices.len() < before {
                heard.store(true, Ordering::Relaxed);
            }
            if devices.is_empty() {
                break;
            }
        }
    };
    tokio::join!(to_the_chat, to_each);
}

/// The same, for one device.
#[derive(Serialize, Deserialize)]
struct Direct {
    room: OwnedRoomId,
    #[serde(flatten)]
    out: Out,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    others: Vec<Out>,
}

/// The approved devices of those who belong in the group, without this person.
async fn devices_of_the_others(room: &Room, without: &UserId) -> Result<Vec<Device>> {
    let encryption = room.client().encryption();
    let book: Book = load(&room.client(), &key(room)).await?;
    let mut all = Vec::new();
    for member in room.members_no_sync(RoomMemberships::JOIN).await? {
        let user = member.user_id();
        let is_own = user == room.own_user_id();
        if user == without || !is_own && !book.words.has(user) {
            continue;
        }
        let identity = encryption.get_user_identity(user).await?;
        if !is_own && identity.is_none_or(|identity| identity.needs_approval()) {
            continue;
        }
        let devices = encryption.get_user_devices(user).await?;
        all.extend(devices.devices().filter(|device| {
            device.is_cross_signed_by_owner()
                && !device.is_blacklisted()
                && !(is_own && Some(device.device_id()) == room.client().device_id())
        }));
    }
    Ok(all)
}

/// Look whether that's what a message says.
///
/// It counts from whoever is out, from the user's own devices, from the person whose invitation was
/// accepted, and from whoever may take them out. Otherwise any member could shut out all others.
pub(crate) async fn read_who_is_out(
    room: &Room,
    event: &Raw<AnySyncTimelineEvent>,
    info: Option<&EncryptionInfo>,
) -> Result<bool> {
    let kind = event.get_field::<String>("type").ok().flatten();
    let content = event.get_field::<Value>("content").ok().flatten();
    let content = content.unwrap_or_default();
    let all: Vec<Out> = match kind.as_deref() {
        Some(OUT) => {
            let others = Vec::deserialize(&content["others"]).unwrap_or_default();
            Out::deserialize(&content)
                .into_iter()
                .chain(others)
                .collect()
        }
        _ => Vec::deserialize(&content[OUT]).unwrap_or_default(),
    };
    let Some(info) = info.filter(|_| !all.is_empty()) else {
        return Ok(false);
    };
    // Nobody can say of a later time that somebody won't belong there then. The same message is read more
    // than once, and says it for one time only: without that it would count again each time.
    let written = event.get_field::<u64>(WRITTEN).ok().flatten();
    let written = written.filter(|written| *written <= words_until() + CLOCKS_DIFFER);
    let came = || event.get_field::<u64>("origin_server_ts").ok().flatten();
    let until = written.or_else(came).unwrap_or(0).min(words_until());
    note_who_is_out(room, all, info, until).await
}

async fn note_who_is_out(
    room: &Room,
    mut all: Vec<Out>,
    info: &EncryptionInfo,
    until: u64,
) -> Result<bool> {
    all.truncate(MOST_OUT + 1);
    if !crate::names::is_from_them(&room.client(), info).await {
        return Ok(false);
    }
    let sender = &info.sender;
    let before: Book = load(&room.client(), &key(room)).await?;
    let mut count = Vec::new();
    for out in all {
        if *sender == out.user || before.counts_who_is_out(room, sender, &out.user).await {
            let may = info.sender == room.own_user_id()
                || *sender == out.user
                || may_take_out(room, sender, &out.user).await;
            count.push((out, may));
        }
    }
    // Whoever goes says so themselves, and that can be here before the news of whom they let in. Those
    // words count: they could have said them a moment earlier. When somebody else puts them out, it's
    // not so, or they and the server could bring in whomever they like after that.
    // They're read in `learn`, because the news of all chats wait for this here.
    let (with, is_whole) = match count.iter().any(|(out, _)| out.user == *sender) {
        true => who_is_there(room, sender).await?,
        // Each message of an admin who took somebody out says so, and a group can be large.
        false => Default::default(),
    };
    let after = change(room, |book| {
        for (out, may) in &count {
            let Out {
                user,
                at,
                often,
                still,
            } = out;
            let before = book.words.outside.get(user).copied().unwrap_or(0);
            if user == sender {
                if book.stay.contains(user) {
                    continue;
                }
                if book.words.has(user) {
                    book.goodbyes
                        .insert(user.clone(), goodbye((*at).min(until), &with, is_whole));
                }
                book.said_so.insert(user.clone());
            } else {
                book.stay.remove(user);
                if *may {
                    book.partly.remove(user.as_str());
                }
            }
            let is_own = sender == room.own_user_id() && user != sender;
            // Whoever goes doesn't know how often others say that they came.
            let often = often.filter(|_| user != sender);
            let says_so = |words: &mut Words| {
                if let Some(often) = often {
                    words.out_after(user, often);
                }
                words.left_at(user, (*at).min(until));
            };
            says_so(&mut book.words);
            if *may {
                book.words.went(user, (*at).min(until));
                book.is_out_anyway(user, says_so);
                book.is_sure_if(user, says_so);
                if let Some(still) = still.filter(|_| user != sender) {
                    book.is_still_out(user, still.min(until));
                }
                // This user took them out on another device, and may write only here from now on.
                if is_own {
                    book.say_out_too(Out {
                        user: user.clone(),
                        at: (*at).min(until),
                        often,
                        still: None,
                    });
                }
            } else {
                book.is_unsure(user, before);
            }
        }
    })
    .await?;
    Ok(after.words != before.words)
}

async fn left(room: &Room, user: &UserId, by: &UserId, time: u64) -> Result<()> {
    let own = room.own_user_id();
    let (with, is_whole) = who_is_there(room, user).await?;
    change(room, |book| {
        // Whom they let in before they went is still in the chat. After a break, both can come
        // together. All other chats wait for this here, so nobody is asked anything yet.
        if user != own && book.words.has(user) {
            book.goodbyes
                .insert(user.to_owned(), goodbye(time, &with, is_whole));
        }
        book.said_so.remove(user);
        book.stay.remove(user);
        if by != user {
            book.partly.remove(user.as_str());
        }
        book.words.left_at(user, time);
        book.words.went(user, time.min(right_now() + CLOCKS_DIFFER));
        book.is_out_anyway(user, |words| words.left_at(user, time));
        if !book.words.has(user) {
            book.out_unsure.remove(user);
        }
    })
    .await?;
    Ok(())
}

fn goodbye(at: u64, with: &BTreeSet<OwnedUserId>, is_whole: bool) -> Goodbye {
    Goodbye {
        at,
        heard: there(),
        with: with.clone(),
        is_whole,
    }
}

/// Those in the chat, or invited, when somebody goes who could have let them in. And whether that's all.
async fn who_is_there(room: &Room, gone: &UserId) -> Result<(BTreeSet<OwnedUserId>, bool)> {
    let book: Book = load(&room.client(), &key(room)).await?;
    if !book.words.has(gone) {
        return Ok((BTreeSet::new(), true));
    }
    let there = everyone_there(room).await?;
    Ok((there, room.are_members_synced()))
}

/// Those in the chat, or invited, as far as that's known.
async fn everyone_there(room: &Room) -> Result<BTreeSet<OwnedUserId>> {
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    Ok(there.iter().map(|one| one.user_id().to_owned()).collect())
}

/// Read what those said who went, until they went. A server that keeps to itself that they went, and lets
/// them say more, gets nobody in by that.
async fn learn_late(room: &Room, before: Book) -> Result<Book> {
    // Whom they name counts only once this device knows that they're in the chat.
    if !room.are_members_synced() {
        let _ = crate::error::soon(room.sync_members()).await;
    }
    // Who was there when they went is settled the first time that it's known. Otherwise the server could
    // hold back an answer, and show somebody later as one who came before that.
    let there = match room.are_members_synced() {
        true => Some(room.members_no_sync(RoomMemberships::ACTIVE).await?),
        false => None,
    };
    let goodbyes = change(room, |book| {
        book.goodbyes
            .retain(|_, one| crate::clock::there_at_least() < one.heard.saturating_add(A_GOODBYE));
        for one in book.goodbyes.values_mut().filter(|one| !one.is_whole) {
            for member in there.iter().flatten() {
                if since(member).is_some_and(|since| since <= one.heard) {
                    one.with.insert(member.user_id().to_owned());
                }
            }
            one.is_whole = there.is_some();
        }
    });
    let goodbyes = goodbyes.await?.goodbyes;
    for (user, goodbye) in &goodbyes {
        let (signed, is_newest) = last_words_of(room, user).await?;
        if let Some(signed) = signed {
            let words = BTreeMap::from([(user.clone(), signed)]);
            learn_from(room, words, Some((user, goodbye))).await?;
        }
        if is_newest && room.are_members_synced() {
            change(room, |book| {
                // Unless they went once more meanwhile.
                if book.goodbyes.get(user) == Some(goodbye) {
                    book.goodbyes.remove(user);
                }
            })
            .await?;
        }
    }
    let after = learn_from(room, all_words(room).await?, None).await?;
    let new = |one: &&OwnedUserId| after.words.has(one) && !before.words.has(one);
    let new: Vec<_> = after.words.inside.keys().filter(new).cloned().collect();
    if new.is_empty() {
        return Ok(after);
    }
    change(room, |book| book.late.extend(new)).await
}

/// What somebody said, and whether that's all: without a connection there can be more.
async fn last_words_of(room: &Room, user: &UserId) -> Result<(Option<Signed>, bool)> {
    let known = all_words(room).await?.remove(user);
    Ok(match ask_for_words_of(room, user).await {
        Some(Ok(signed)) => (Some(signed), true),
        Some(Err(())) => (known, true),
        None => (known, false),
    })
}

/// This user accepted the invitation of someone, and so believes whom that person let in. What this user
/// said before comes first: they may have been in the group when that person went the last time.
///
/// Nobody has signed the invitation. The server can show one into a group that this device knows, in the name of
/// somebody who was taken out of it or never was in it. So there the host belongs in it by the word of the others,
/// like everybody else.
pub(crate) async fn accepted(room: &Room, host: &UserId) -> Result<()> {
    if let Err(error) = learn_from(room, BTreeMap::new(), None).await {
        tracing::warn!("What was noted about a chat isn't known: {error}");
    }
    let own = room.own_user_id();
    change(room, |book| {
        // The invitation that they accepted before led nowhere.
        if let Some(other) = book.invited_by.clone().filter(|other| other != host) {
            book.take_back_host(&other);
        }
        if book.knows_better_than(host, own) {
            return;
        }
        if !book.words.has(host) {
            book.invited_by = Some(host.to_owned());
        }
        book.words.let_in(host);
        book.hosts.insert(host.to_owned());
    })
    .await?;
    Ok(())
}

/// The invitation wasn't good any more. Somebody else can ask this user in later.
pub(crate) async fn not_accepted(room: &Room, host: &UserId) -> Result<()> {
    change(room, |book| {
        if book.invited_by.as_deref() == Some(host) {
            book.take_back_host(host);
        }
    })
    .await?;
    Ok(())
}

/// Whoever invited this user belongs here for good once they're in the group, and no other device of theirs can still
/// say that it knows the group better.
async fn settle_host(room: &Room) -> Result<()> {
    let book: Book = load(&room.client(), &key(room)).await?;
    if book.invited_by.is_some()
        && room.state() == RoomState::Joined
        && !crate::own::is_new(&room.client()).await?
    {
        change(room, |book| book.invited_by = None).await?;
    }
    Ok(())
}

/// The same once this user is in the chat, and can read there what they said themselves back then.
pub(crate) async fn came_in(room: &Room, host: &UserId) -> Result<()> {
    settle_host(room).await?;
    let own = room.own_user_id();
    let Some(signed) = words_of(room, own).await else {
        return Ok(());
    };
    let words = BTreeMap::from([(own.to_owned(), signed)]);
    let before: Book = load(&room.client(), &key(room)).await?;
    let after = learn_from(room, words, None).await?;
    // Unless the host went meanwhile.
    if before.words.has(host)
        && !after.words.has(host)
        && their_place(room, host)
            .await
            .is_some_and(|(what, _)| what == "join")
    {
        change(room, |book| {
            // The server can take its time with that answer, and somebody can have said meanwhile that the host
            // is out.
            let gone = |book: &Book| book.words.outside.get(host).copied();
            if gone(book) == gone(&after) && book.out_unsure == after.out_unsure {
                book.words.let_in(host);
            }
        })
        .await?;
    }
    Ok(())
}

/// A group with these people is being made.
pub(crate) async fn begin(client: &Client, name: &str, people: &[OwnedUserId]) -> Result<()> {
    let mut begun: Vec<(String, Vec<OwnedUserId>)> = load(client, BEGUN).await?;
    begun.push((name.to_owned(), people.to_vec()));
    // Those that never came to anything.
    let old = begun.len().saturating_sub(20);
    begun.drain(..old);
    save(client, BEGUN, &begun).await
}

/// It's made, and this device has noted who is in it. The server can't show another one as that one
/// later.
pub(crate) async fn is_made(client: &Client, name: &str, people: &[OwnedUserId]) -> Result<()> {
    let mut begun: Vec<(String, Vec<OwnedUserId>)> = load(client, BEGUN).await?;
    if let Some(at) = begun
        .iter()
        .position(|(its, with)| its == name && with == people)
    {
        begun.remove(at);
        save(client, BEGUN, &begun).await?;
    }
    Ok(())
}

/// Whether this device has noted who belongs in this chat. It does that only for groups.
pub(crate) async fn knows_people(room: &Room) -> Result<bool> {
    let book: Book = load(&room.client(), &key(room)).await?;
    let own = room.own_user_id();
    Ok(book.words.inside.keys().any(|user| user != own))
}

/// What the members of a chat say about each other, as far as it's here.
async fn all_words(room: &Room) -> Result<BTreeMap<OwnedUserId, Signed>> {
    let events = room.get_state_events(StateEventType::from(PEOPLE)).await?;
    Ok(events
        .into_iter()
        .filter_map(|event| match event {
            RawAnySyncOrStrippedState::Sync(event) => {
                let event: Value = event.deserialize_as_unchecked().ok()?;
                // Whoever signed counts, not whoever sent it.
                let user = UserId::parse(event["state_key"].as_str()?).ok()?;
                Some((user, serde_json::from_value(event["content"].clone()).ok()?))
            }
            _ => None,
        })
        .collect())
}

/// What this user's devices noted in the account.
async fn own_note(room: &Room) -> Result<Option<Signed>> {
    let note = room
        .account_data(RoomAccountDataEventType::from(PEOPLE))
        .await?;
    let note = note.and_then(|note| note.deserialize_as_unchecked::<Value>().ok());
    Ok(note.and_then(|note| serde_json::from_value(note["content"].clone()).ok()))
}

/// The same as [`all_words`], from the server. News can take long on a bad connection, and a message goes
/// through before them. Only those who may let somebody in are asked for.
///
/// Whoever invited these strangers is asked about first. Nothing if the server gave no answer at all.
async fn ask_for_words(
    room: &Room,
    strangers: &[OwnedUserId],
) -> Result<Option<BTreeMap<OwnedUserId, Signed>>> {
    let book: Book = load(&room.client(), &key(room)).await?;
    let levels = room.power_levels().await.ok();
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let who = there.iter().map(|member| member.user_id()).filter(|user| {
        let may = levels.as_ref().is_none_or(|all| all.user_can_invite(user));
        may && (**user == *room.own_user_id() || book.words.has(user))
    });
    let mut who: Vec<_> = who.collect();
    let hosts = there.iter().filter(|member| {
        let user = member.user_id();
        strangers.iter().any(|stranger| *stranger == *user)
    });
    let hosts: BTreeSet<_> = hosts.map(|member| member.event().sender()).collect();
    // Once the newcomer is here, the server says only that they joined. Mostly an admin has invited them, and of
    // the others each time some more are asked.
    let turn = usize::try_from(right_now() / 1000).unwrap_or(0) % who.len().max(1);
    who.rotate_left(turn);
    who.sort_by_key(|user| {
        let is_admin = levels.as_ref().is_some_and(|all| all.user_can_kick(user));
        (!hosts.contains(user), !is_admin)
    });
    let asked = who.into_iter().take(MOST_ASKED);
    let asked = asked.map(async |user| (user.to_owned(), ask_for_words_of(room, user).await));
    let answers = join_all(asked).await;
    if !answers.is_empty() && answers.iter().all(|(_, answer)| answer.is_none()) {
        return Ok(None);
    }
    let said = answers
        .into_iter()
        .filter_map(|(user, answer)| Some((user, answer?.ok()?)));
    Ok(Some(said.collect()))
}

/// One that hangs doesn't take the others' answers along.
async fn words_of(room: &Room, user: &UserId) -> Option<Signed> {
    ask_for_words_of(room, user).await?.ok()
}

/// Nothing without an answer, and an error if the server has nothing to read.
async fn ask_for_words_of(room: &Room, user: &UserId) -> Option<Result<Signed, ()>> {
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::from(PEOPLE),
        user.to_string(),
    );
    let answer = tokio::time::timeout(ON_ITS_WAY, room.client().send(ask).into_future());
    Some(match answer.await.ok()? {
        Ok(answer) => serde_json::from_str(answer.event_or_content.get()).map_err(drop),
        Err(error) => {
            error.as_client_api_error()?;
            Err(())
        }
    })
}

/// The book. If somebody is another one by now than when their word counted, whom they let in is out of it.
async fn read_with_care(room: &Room) -> Result<Book> {
    let client = room.client();
    let mut book: Book = load(&client, &key(room)).await?;
    let is_any_named = book.who.keys().any(|place| device_in(place).is_some());
    if !book.on_trust.is_empty() || is_any_named {
        let is_whole = room.are_members_synced();
        let there = everyone_there(room).await?;
        let out = client.encryption().who_is_kept_out().await;
        let out = out.map_err(crate::disappearing::internal)?;
        let is_out = |mark: &str| {
            let id = crate::devices::id_in(mark);
            // Whoever can write into the account can be any of them.
            mark == NOTE && !out.is_empty() || out.iter().any(|one| one.as_str() == id)
        };
        book = change(room, |book| {
            book.who
                .retain(|place, _| !device_in(place).is_some_and(&is_out));
            book.forget_whom_nobody_saw(&there, is_whole, is_out)
        })
        .await?;
    }
    let by: BTreeSet<_> = book.through.values().flatten().collect();
    let by: Vec<_> = by
        .into_iter()
        .map(|(user, name)| (user.clone(), name.clone()))
        .collect();
    if by.is_empty() {
        return Ok(book);
    }
    let mut wrong = BTreeSet::new();
    let told = crate::own::load(&client).await?;
    for one in &by {
        let (user, name) = one;
        // Whoever has a new identity that the user hasn't looked at gets nothing anyway.
        let identity = client.encryption().get_user_identity(user).await?;
        let identity = identity.filter(|identity| !identity.needs_approval());
        // They have a new one since, and the user said that it's still them.
        if let Some(identity) = &identity
            && identity.earlier().contains(name)
            && told
                .get(user)
                .is_none_or(|told| identity.known_as().as_ref() == Some(told))
        {
            continue;
        }
        let now = identity.and_then(|identity| identity.fingerprint());
        let is_other = now.is_some_and(|now| now != *name);
        let is_other_there = || told.get(user).is_some_and(|told| told != name);
        if is_other || is_other_there() && accepted_as(&client, user).await?.as_ref() != Some(name)
        {
            wrong.insert(one.clone());
        }
    }
    if wrong.is_empty() {
        return Ok(book);
    }
    tracing::warn!("Somebody who said who is in a chat was somebody else");
    change(room, |book| {
        let people = wrong.iter().map(|(user, _)| user.clone()).collect();
        book.unlearn(&people, |user, name| {
            !wrong.contains(&(user.to_owned(), name.to_owned()))
        });
    })
    .await
}

/// What this person says, and by which key.
async fn read_by_whom(room: &Room, user: &UserId, signed: &Signed) -> Option<(Said, String)> {
    let name = async || {
        let identity = room.client().encryption().get_user_identity(user).await;
        identity
            .ok()
            .flatten()
            .and_then(|identity| identity.fingerprint())
    };
    // The server can show another one in between.
    for _ in 0..3 {
        let before = name().await;
        let said = signed.read(room, user).await?;
        if let Some(now) = name().await.filter(|now| Some(now) == before.as_ref()) {
            return Some((said, now));
        }
    }
    None
}

/// Read whatever is new from the people who belong in the chat.
async fn learn(room: &Room) -> Result<Book> {
    read_with_care(room).await?;
    let book = learn_from(room, all_words(room).await?, None).await?;
    if book.goodbyes.is_empty() {
        return Ok(book);
    }
    learn_late(room, book).await
}

/// `left` is somebody who went, and when: whom they say they let in after that doesn't count.
async fn learn_from(
    room: &Room,
    words: BTreeMap<OwnedUserId, Signed>,
    left: Option<(&UserId, &Goodbye)>,
) -> Result<Book> {
    let own = room.own_user_id();
    let mut book: Book = load(&room.client(), &key(room)).await?;
    // Whoever has a device that was removed can still sign words in this user's name, in the group and in the
    // account. What the user's others know they also say encrypted (`tell_about_group`).
    let is_any_out = crate::devices::is_any_out(&room.client()).await?;
    if book.from_before {
        // Another device of this user knows it already, and the server can have changed the list since.
        let noted = match own_note(room).await?.filter(|_| !is_any_out) {
            Some(note) => {
                let note = note.read(room, own).await;
                note.is_some_and(|note| note.heard.is_some())
            }
            None => false,
        };
        let were_here = book.were_here.clone();
        if !noted && were_here.is_empty() && !room.are_members_synced() {
            let _ = crate::error::soon(room.sync_members()).await;
        }
        if noted {
            book = change(room, |book| {
                book.from_before = false;
                book.were_here.clear();
            })
            .await?;
        } else if !were_here.is_empty() {
            // By now the server can have put somebody else into it.
            book = change(room, |book| book.were_there(were_here.clone(), own)).await?;
        } else if room.are_members_synced() {
            let there = here_by_now(room).await?;
            book = change(room, |book| book.were_there(there.clone(), own)).await?;
        }
    }
    if book == Book::default() {
        book = adopt(room).await?;
    }

    let mut all: Vec<(String, OwnedUserId, Signed)> = words
        .into_iter()
        .map(|(user, signed)| (user.to_string(), user, signed))
        .collect();
    if let Some(note) = own_note(room).await? {
        all.push((NOTE.to_owned(), own.to_owned(), note));
    }
    // What the user says in the group is for the others, and has no place for by whose word it is.
    all.retain(|(place, user, _)| user != own || place == NOTE && !is_any_out);
    // What somebody may say there counts as soon as the server says so, and that can come after their words.
    let roles = name_of_roles(room, &book).await;
    // An app from before noted only the name, also of those that it didn't let count.
    let is_read = |read: &String, signed: &Signed| {
        let name = signed.name();
        *read == format!("{name} {ALL_OF_IT}") || *read == format!("{name} {roles}")
    };
    all.retain(|(place, _, signed)| {
        !(book.read.get(place)).is_some_and(|read| is_read(read, signed))
    });

    let mut seen = everyone_seen(room).await?;
    let mut are_all_here = room.are_members_synced();
    let mut asked = false;
    // Each one can bring others in who have something to say.
    loop {
        let next = all.iter().position(|(place, user, signed)| {
            user == own
                || book.words.has(user)
                || book.counts_partly(place, &signed.name(), user)
                || left.is_some_and(|(gone, _)| gone == user)
        });
        let Some(next) = next else { break };
        let (place, user, signed) = all.swap_remove(next);
        let Some((mut said, name)) = read_by_whom(room, &user, &signed).await else {
            tracing::warn!("Nobody knows whether {user} said who is in a chat");
            continue;
        };
        if user != own && is_told_otherwise(&room.client(), &user).await? {
            tracing::warn!("{user} isn't who another device of this user knows");
            continue;
        }
        if user == own {
            if said.heard.is_none() || was_misled(&room.client(), &mut said).await? {
                tracing::warn!("Another device of this user believed somebody else in a chat");
                continue;
            }
            said.without_nameless();
        }
        let by = if user == own {
            said.heard.take().unwrap_or_default()
        } else {
            let by = Who::from([(user.clone(), name.clone())]);
            let inside = said.words.inside.keys();
            inside.map(|one| (one.clone(), by.clone())).collect()
        };
        // Whoever has just come into a group has seen only some of the others. These words may not count
        // any more later on, when the person who said them is gone.
        if user != own && !are_all_here && !asked && said.clone().only_about(&seen) {
            asked = true;
            match crate::error::soon(room.sync_members()).await {
                Ok(_) => {
                    are_all_here = true;
                    seen = everyone_seen(room).await?;
                }
                Err(error) => tracing::info!("Who is in a group isn't known yet: {error}"),
            }
        }
        // Somebody can be let in a moment before they're seen. Then these words are read once more.
        let again = user != own && said.only_about(&seen);
        let too_late = match left {
            Some((gone, goodbye)) if gone == user => {
                said.words
                    .inside
                    .retain(|user, _| goodbye.with.contains(user));
                said.named = said.named.filter(|named| named.at <= goodbye.at);
                said.pictured = said.pictured.filter(|pictured| pictured.at <= goodbye.at);
                said.words.only_until(goodbye.at)
            }
            _ => false,
        };
        // The same goes for those who were here once: they count as let in again only when they come.
        let not_yet = user != own && {
            let gone = RoomMemberships::LEAVE | RoomMemberships::BAN;
            let gone = room.members_no_sync(gone).await?;
            let before = said.words.inside.len();
            for member in &gone {
                let (one, went) = (member.user_id(), since(member).unwrap_or(0));
                if said.words.at.get(one).is_none_or(|at| *at > went) {
                    said.words.inside.remove(one);
                }
            }
            said.words.inside.len() < before
        };
        // Of somebody without a name for their keys the words say only that the server showed them.
        // The next one could be shown somebody else under that address.
        if user != own {
            said.words
                .inside
                .retain(|one, _| *one == user || one == own || said.who.contains_key(one));
        }
        let again = again || too_late || not_yet;
        // A time from after they were signed is made up, and would be a later one each time they're read.
        if said.number > 0 {
            let until = said.number.saturating_add(2 * CLOCKS_DIFFER);
            let all = said.words.at.values_mut();
            all.for_each(|at| *at = (*at).min(until));
        }
        said.words = said.words.said_by(&user, right_now());
        let mut took_out = Vec::new();
        let mut may_not = false;
        for out in said.words.outside.keys().cloned().collect::<Vec<_>>() {
            // Of those of whom the user said that they belong here it's known that they say themselves
            // that they left, and whoever believed them passes it on. An admin who takes one of them
            // out says so in a message.
            let is_settled = user != own && book.stay.contains(&out);
            let counts = is_settled || book.counts_who_is_out(room, &user, &out).await;
            may_not |= !counts;
            if is_settled || !counts {
                said.words.outside.remove(&out);
                said.words.gone.remove(&out);
            } else {
                let may = user == own || may_take_out(room, &user, &out).await;
                if !may {
                    said.words.gone.remove(&out);
                }
                took_out.push((out, may));
            }
        }
        // A name from tomorrow doesn't count today.
        let latest = [
            said.named.as_ref().map(|one| one.at),
            said.pictured.as_ref().map(|one| one.at),
        ];
        if user == own {
            (book.refused).take_out_of(&mut said.named, &mut said.pictured);
        }
        let now = words_until() + CLOCKS_DIFFER;
        let again = again || latest.into_iter().flatten().max() > Some(now);
        // Nor does a number from days to come: nothing that they say later would count.
        let (again, number) = match said.number {
            number if number > now => (true, 0),
            number => (again, number),
        };
        let named = match said.named {
            Some(named) if named.at <= now && named.is_fine() => {
                let what = StateEventType::RoomName;
                let may = may_have_set(room, &user, what, &named.name, named.at).await;
                may_not |= !may;
                (may || book.hosts.contains(&user)).then_some((named, may))
            }
            _ => None,
        };
        let pictured = match said.pictured {
            Some(one) if one.at <= now && one.picture.is_fine() => {
                let what = StateEventType::RoomAvatar;
                let shows = one.picture.clone().address().unwrap_or_default();
                let may = may_have_set(room, &user, what, &shows, one.at).await;
                may_not |= !may;
                (may || book.hosts.contains(&user)).then_some((one, may))
            }
            _ => None,
        };
        let are_there = everyone_there(room).await?;
        book = change(room, |book| {
            // The server was asked something meanwhile, and answered when it liked. By now somebody can have
            // taken them out.
            if user != own
                && left.is_none_or(|(gone, _)| gone != user)
                && !book.words.has(&user)
                && !book.counts_partly(&place, &signed.name(), &user)
            {
                return;
            }
            if let Some((named, may)) = named {
                // Somebody who may says it as well.
                if may && user != own {
                    book.refused.named.remove(&named.at);
                }
                // One from days to come was believed by mistake.
                let known = book.named.as_ref().filter(|one| one.at <= now);
                let known = known.map(Named::order);
                if counts_more(known, book.named_unsure, named.order(), may) {
                    book.named = Some(named);
                    book.named_here = false;
                    book.named_unsure = !may;
                    book.named_before = None;
                }
            }
            if let Some((pictured, may)) = pictured {
                if may && user != own {
                    book.refused.pictured.remove(&pictured.at);
                }
                let known = book.pictured.as_ref().filter(|one| one.at <= now);
                let known = known.map(Pictured::order);
                if counts_more(known, book.pictured_unsure, pictured.order(), may) {
                    book.pictured = Some(pictured);
                    book.pictured_here = false;
                    book.pictured_unsure = !may;
                    book.pictured_before = None;
                }
            }
            let outside = book.words.outside.clone();
            let before = book.words.clone();
            book.take_in(&said.words, &by);
            if user == own {
                book.hear_for_me(said.for_me, &before);
                let new = said.words.inside.keys().filter(|one| *one != own);
                book.note_trust(new, &before, NOTE);
            }
            for (out, may) in took_out {
                if may {
                    book.partly.remove(out.as_str());
                    let often = said.words.outside.get(&out).copied().unwrap_or(0);
                    if user != own {
                        book.is_out_anyway(&out, |words| words.out_after(&out, often));
                    }
                    book.is_sure_if(&out, |words| words.out_after(&out, often));
                } else {
                    book.is_unsure(&out, outside.get(&out).copied().unwrap_or(0));
                }
            }
            if user == own {
                let named = said.words.inside.keys();
                let awaited = named
                    .filter(|one| !are_there.contains(*one) && *one != own && said.words.has(one));
                book.awaited.extend(awaited.cloned().collect::<Vec<_>>());
            }
            if user == own {
                book.settle();
            }
            book.knows_as(&place, said.who, name, number, signed.name());
            if again {
                book.read.remove(&place);
                // Those of somebody who went are read again as long as they stand in `goodbyes`.
                if are_all_here || left.is_some() {
                    book.partly.remove(&place);
                } else {
                    book.partly.insert(place, signed.name());
                }
            } else {
                book.partly.remove(&place);
                let how_far = if may_not { &roles } else { ALL_OF_IT };
                let read = format!("{} {how_far}", signed.name());
                book.read.insert(place, read);
            }
        })
        .await?;
    }

    // Whoever isn't there any more comes back only when somebody lets them in again.
    let gone = RoomMemberships::LEAVE | RoomMemberships::BAN;
    let gone = room.members_no_sync(gone).await?;
    if gone.iter().any(|member| book.words.has(member.user_id())) {
        book = change(room, |book| {
            for member in &gone {
                // It can be from before somebody let them in again.
                let time = since(member);
                book.words
                    .left_at(member.user_id(), time.unwrap_or(u64::MAX));
                if let Some(time) = time {
                    let time = time.min(right_now() + CLOCKS_DIFFER);
                    book.words.went(member.user_id(), time);
                }
                if !book.words.has(member.user_id()) {
                    book.out_unsure.remove(member.user_id());
                }
            }
        })
        .await?;
    }
    if room.are_members_synced() {
        let there = everyone_there(room).await?;
        book = change(room, |book| book.forget_who_never_came(&there)).await?;
    }
    Ok(book)
}

/// Stands behind the name of words of which everything counts that they say.
const ALL_OF_IT: &str = "all";

/// On what it depends whether somebody's word counts there: who may do what, who gave the group its name and its
/// picture, and whose invitation the user accepted.
async fn name_of_roles(room: &Room, book: &Book) -> String {
    let mut all = Sha256::new();
    let kinds = [
        StateEventType::RoomPowerLevels,
        StateEventType::RoomName,
        StateEventType::RoomAvatar,
    ];
    for kind in kinds {
        if let Ok(Some(RawAnySyncOrStrippedState::Sync(one))) = room.get_state_event(kind, "").await
        {
            let one: Value = one.deserialize_as_unchecked().unwrap_or_default();
            all.update(json!([one["sender"], one["content"]]).to_string());
        }
        all.update([0]);
    }
    for host in &book.hosts {
        all.update(host.as_bytes());
        all.update([0]);
    }
    let name = all.finalize();
    name[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether a name for the group replaces the one that's known, of that time. The person who invited this
/// user may name it for them only as long as nobody has done so who may do it for all.
fn counts_more<T: Ord>(known: Option<T>, is_unsure: bool, at: T, may: bool) -> bool {
    let is_newer = known.as_ref().is_none_or(|known| *known < at);
    if may {
        is_newer || is_unsure
    } else {
        known.is_none() || is_unsure && is_newer
    }
}

/// Also those who went.
async fn everyone_seen(room: &Room) -> Result<BTreeSet<OwnedUserId>> {
    let seen = room.members_no_sync(RoomMemberships::all()).await?;
    Ok(seen.iter().map(|one| one.user_id().to_owned()).collect())
}

/// The app ended while it made this group, before it could note who is in it.
async fn adopt(room: &Room) -> Result<Book> {
    let own = room.own_user_id();
    let made_here = room
        .creators()
        .is_some_and(|all| all.iter().any(|one| one == own));
    if !made_here {
        return Ok(Book::default());
    }
    let begun: Vec<(String, Vec<OwnedUserId>)> = load(&room.client(), BEGUN).await?;
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let others: Vec<OwnedUserId> = there
        .iter()
        .map(|member| member.user_id().to_owned())
        .filter(|user| user != own)
        .collect();
    let ours = begun.into_iter().find(|(name, people)| {
        room.name().as_ref() == Some(name) && others.iter().all(|user| people.contains(user))
    });
    let Some((name, people)) = ours.filter(|_| !others.is_empty()) else {
        return Ok(Book::default());
    };
    note_let_in(room, &people, &BTreeMap::new()).await?;
    is_made(&room.client(), &name, &people).await?;
    load(&room.client(), &key(room)).await
}

/// Whether this person belongs in the chat, whatever the server says.
pub(crate) async fn belongs(room: &Room, user: &UserId) -> bool {
    match rooms::with_whom(room).await {
        Ok(Some(contact)) => return *contact == *user,
        Ok(None) => (),
        Err(_) => return false,
    }
    let has = |book: Book| book.words.has(user);
    let known = read_with_care(room).await;
    known.is_ok_and(has) || learn(room).await.is_ok_and(has)
}

/// The people in a group whom nobody let in who belongs there. Only the server says that they're in it.
///
/// Chats for two are held to the one person instead, see `rooms::intruders`.
pub(crate) async fn strangers(room: &Room) -> Result<Vec<OwnedUserId>> {
    if room.state() != RoomState::Joined || rooms::with_whom(room).await?.is_some() {
        return Ok(Vec::new());
    }
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let mut others: Vec<_> = there
        .iter()
        .map(|member| member.user_id().to_owned())
        .filter(|user| user != room.own_user_id())
        .collect();
    let book = read_with_care(room).await?;
    others.retain(|user| !book.words.has(user));
    if !others.is_empty() {
        // Until the whole list has been here once, nobody knows who was there before there were books. Then
        // it's everybody: the server could hold it back until somebody else is on it.
        let book = learn(room).await?;
        others.retain(|user| !book.words.has(user));
    }
    Ok(others)
}

/// The same as [`belongs`], but only as far as this device knows already. Anybody can make it look.
pub(crate) async fn is_known(room: &Room, user: &UserId) -> bool {
    let book = load::<Book>(&room.client(), &key(room)).await;
    book.is_ok_and(|book| book.knows(user))
}

/// Those of them who were let in once, and of whom it's known that they were taken out or left. The server can go on
/// showing them there, because it hasn't heard of it yet, or because it wants to.
pub(crate) async fn were_taken_out(
    room: &Room,
    strangers: &[OwnedUserId],
) -> Result<Vec<OwnedUserId>> {
    let book: Book = load(&room.client(), &key(room)).await?;
    let mut out = strangers.to_vec();
    out.retain(|user| book.words.was_taken_out(user));
    Ok(out)
}

/// The same for a call, which can't wait for the server: it could keep the list of who is there back for as
/// long as it likes, just when somebody was taken out.
pub(crate) async fn strangers_in_time(room: &Room) -> Result<Vec<OwnedUserId>> {
    if let Ok(strangers) = tokio::time::timeout(ON_ITS_WAY / 2, strangers(room)).await {
        return strangers;
    }
    let book: Book = load(&room.client(), &key(room)).await?;
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let there = there.iter().map(|member| member.user_id());
    Ok(there
        .filter(|user| *user != room.own_user_id() && !book.knows(user))
        .map(ToOwned::to_owned)
        .collect())
}

/// The same for somebody who can wait a moment: the word on someone new can come a little later than
/// the news that they're there.
pub(crate) async fn strangers_by_now(room: &Room) -> Result<Vec<OwnedUserId>> {
    Ok(strangers_and_whether_asked(room).await?.0)
}

/// The same for the question whether they belong here. Without a connection nobody knows yet who let them
/// in, and as nothing is sent then either, the question can wait. But not for ever: the server decides when it
/// answers.
pub(crate) async fn strangers_to_ask_about(room: &Room) -> Result<Vec<OwnedUserId>> {
    let began = Instant::now();
    // Whoever made the group may still be saying whom they let in, and a slow line takes a while with that.
    let own = room.get_member_no_sync(room.own_user_id()).await?;
    let came = own.as_ref().and_then(since).unwrap_or(0);
    let book: Book = load(&room.client(), &key(room)).await?;
    let was_invited = !book.hosts.is_empty();
    loop {
        let (strangers, was_asked) = strangers_and_whether_asked(room).await?;
        let ago = Duration::from_millis(right_now().saturating_sub(came));
        let is_early = was_invited && ago < JUST_CAME && began.elapsed() < JUST_CAME;
        if strangers.is_empty() || was_asked && !is_early || began.elapsed() > WITHOUT_AN_ANSWER {
            return Ok(strangers);
        }
        tokio::time::sleep(ON_ITS_WAY / 2).await;
    }
}

async fn strangers_and_whether_asked(room: &Room) -> Result<(Vec<OwnedUserId>, bool)> {
    /// Who they are, since when, when the server is asked about them again, and whether it answered.
    type Seen = (Vec<OwnedUserId>, Instant, Option<Instant>, bool);
    type Known = HashMap<(OwnedUserId, OwnedRoomId), Seen>;
    static KNOWN: LazyLock<std::sync::Mutex<Known>> = LazyLock::new(Default::default);
    let known = || KNOWN.lock().expect("not poisoned");
    let place = (room.own_user_id().to_owned(), room.room_id().to_owned());
    loop {
        let strangers = strangers(room).await?;
        if strangers.is_empty() {
            known().remove(&place);
            return Ok((strangers, true));
        }
        let (since, next, mut was_asked) = match known().get(&place) {
            Some((before, since, next, asked)) if *before == strangers => (*since, *next, *asked),
            _ => (Instant::now(), None, false),
        };
        let ask =
            since.elapsed() >= ON_ITS_WAY / 5 && next.is_none_or(|next| Instant::now() > next);
        let note =
            |next, asked| known().insert(place.clone(), (strangers.clone(), since, next, asked));
        let soon = Some(Instant::now() + ASK_SOON);
        note(if ask { soon } else { next }, was_asked);
        if ask {
            let said = ask_for_words(room, &strangers).await?;
            was_asked |= said.is_some();
            let said = said.unwrap_or_default();
            if said.is_empty() {
                note(soon, was_asked);
            } else {
                note(Some(Instant::now() + ASK_AGAIN), was_asked);
            }
            learn_from(room, said, None).await?;
            continue;
        }
        if since.elapsed() >= ON_ITS_WAY {
            say_why(room, &strangers).await;
            return Ok((strangers, was_asked));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// What each of the others says about them, so that a log can tell why nobody here knows them. Once a
/// minute for each chat.
async fn say_why(room: &Room, strangers: &[OwnedUserId]) {
    static SAID: LazyLock<std::sync::Mutex<HashMap<OwnedRoomId, Instant>>> =
        LazyLock::new(Default::default);
    {
        let mut said = SAID.lock().expect("not poisoned");
        let id = room.room_id();
        if said
            .get(id)
            .is_some_and(|last| last.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        said.insert(id.to_owned(), Instant::now());
    }
    let Ok(book) = load::<Book>(&room.client(), &key(room)).await else {
        return;
    };
    let numbers = |words: &Words, user: &UserId| {
        let all = [&words.inside, &words.outside, &words.at];
        all.map(|all| all.get(user).copied().unwrap_or_default())
    };
    let words = all_words(room).await.unwrap_or_default();
    for stranger in strangers {
        let mut others = Vec::new();
        for (user, signed) in &words {
            let theirs = signed.read(room, user).await;
            let theirs = theirs.map(|said| numbers(&said.words, stranger));
            let read = book.read.get(user.as_str());
            let is_read = read.is_some_and(|read| read.starts_with(&signed.name()));
            others.push((user, book.words.has(user), is_read, theirs));
        }
        let here = numbers(&book.words, stranger);
        tracing::warn!("Nobody let {stranger} in: here {here:?}, the others say {others:?}");
    }
}

/// As whom this device knows the people in the book. Nobody whose changed identity the user hasn't
/// looked at yet. And nobody who is only known from this group: that's what the server showed here,
/// and told by one newcomer it would look right to the next one.
///
/// And those of them whom it knows without the word of this user's other devices.
async fn known_as(room: &Room, book: &Book) -> Result<(Who, Who)> {
    let client = room.client();
    let encryption = client.encryption();
    let (mut who, mut without_devices) = (Who::new(), Who::new());
    let out = encryption.who_is_kept_out().await;
    let out = out.map_err(crate::disappearing::internal)?;
    let unclear = crate::devices::unclear(&client).await?;
    let counts = |mark: &str| {
        let id = crate::devices::id_in(mark);
        !unclear(mark) && !out.iter().any(|one| one.as_str() == id)
    };
    let users: Vec<OwnedUserId> = book.words.inside.keys().cloned().collect();
    for user in users {
        if user != room.own_user_id()
            && book.words.has(&user)
            && let Some(identity) = encryption.get_user_identity(&user).await?
            && !identity.needs_approval()
            && let Some(name) = identity.fingerprint()
        {
            let is_known = book.mine.contains(&user)
                || book.hosts.contains(&user)
                || book.old.contains(&user)
                || identity.is_verified()
                || book.knew.get(&user) == Some(&name)
                || accepted_as(&client, &user).await?.as_ref() == Some(&name);
            // Every device that was signed in once can write into the note.
            let (note, others): (Vec<_>, Vec<_>) = book
                .said_by(&user)
                .filter(|(_, one)| **one == name)
                .partition(|(place, _)| *place == NOTE);
            let is_known = is_known || !others.is_empty();
            if is_known || !note.is_empty() || book.is_known_by_device(&user, &name, counts) {
                who.insert(user.clone(), name.clone());
            }
            if is_known {
                without_devices.insert(user, name);
            }
        }
    }
    let there = who.keys().cloned().collect();
    for user in known_otherwise_in(room, book, there, true).await? {
        who.remove(&user);
        without_devices.remove(&user);
    }
    Ok((who, without_devices))
}

/// Whether this device sees somebody else here than the one whom the user's other devices know. Only what
/// those said counts for this: anybody in a group could say it of the others in it.
pub(crate) async fn is_told_otherwise(client: &Client, user: &UserId) -> Result<bool> {
    let told = crate::own::load(client).await?;
    let Some(told) = told.get(user) else {
        return Ok(false);
    };
    let identity = client.encryption().get_user_identity(user).await?;
    let identity = identity.filter(|identity| !identity.is_verified());
    let Some(now) = identity.and_then(|identity| identity.fingerprint()) else {
        return Ok(false);
    };
    Ok(now != *told && accepted_as(client, user).await?.as_ref() != Some(&now))
}

/// Whether a device of this user wrote that while it took somebody else for one of those whose word it
/// went by. The server can show a new device whomever it likes, until another one tells it better.
async fn was_misled(client: &Client, said: &mut Said) -> Result<bool> {
    let heard = said.heard.get_or_insert_default();
    let whose: BTreeSet<_> = heard.values().flatten().collect();
    let whose: Vec<_> = whose
        .into_iter()
        .map(|(user, name)| (user.clone(), name.clone()))
        .collect();
    if whose.is_empty() {
        return Ok(false);
    }
    let mut new_names = Who::new();
    let told = crate::own::load(client).await?;
    let is_new = crate::own::is_new(client).await?;
    for (user, name) in &whose {
        if told.get(user) == Some(name) {
            continue;
        }
        let identity = client.encryption().get_user_identity(user).await?;
        let now = identity
            .as_ref()
            .and_then(|identity| identity.fingerprint());
        // Somebody can have a new identity since that was written. This device has only just seen them, and
        // knows nothing better than the one that wrote it, unless the user said something about them here.
        let is_known_here = identity
            .as_ref()
            .is_some_and(|identity| identity.is_verified())
            || accepted_as(client, user).await?.is_some();
        if is_new && !is_known_here && told.get(user).is_none() {
            new_names.extend(now.map(|now| (user.clone(), now)));
            continue;
        }
        let Some(identity) = identity else {
            continue;
        };
        // The one that wrote it hasn't heard yet that they have a new one.
        if identity.earlier().contains(name)
            && let Some(known) = identity.known_as()
        {
            new_names.insert(user.clone(), known);
            continue;
        }
        let is_theirs = now.as_ref() == Some(name);
        let is_fine = identity.is_verified()
            || accepted_as(client, user).await?.as_ref() == Some(name)
            || (told.get(user).is_none() && !identity.needs_approval());
        if !is_theirs || !is_fine {
            return Ok(true);
        }
    }
    for by in heard.values_mut() {
        for (user, name) in by {
            if let Some(now) = new_names.get(user) {
                name.clone_from(now);
            }
        }
    }
    Ok(false)
}

/// Another device of this user knows some of these as somebody else. Whatever they said in the chats is
/// forgotten, and whom they brought in by it.
pub(crate) async fn unlearn(client: &Client, people: &[OwnedUserId]) -> Result<()> {
    let mut wrong = BTreeSet::new();
    for user in people {
        if is_told_otherwise(client, user).await? {
            wrong.insert(user.clone());
        }
    }
    if wrong.is_empty() {
        return Ok(());
    }
    let told = crate::own::load(client).await?;
    let mut earlier = BTreeSet::new();
    for user in &wrong {
        let identity = client.encryption().get_user_identity(user).await?;
        let names = identity.map(|identity| identity.earlier());
        earlier.extend(names.into_iter().flatten().map(|name| (user.clone(), name)));
    }
    for room in client.joined_rooms() {
        let mut book: Book = load(client, &key(&room)).await?;
        let is_right = |user: &UserId, name: &str| {
            told.get(user).is_some_and(|told| told == name)
                || earlier.contains(&(user.to_owned(), name.to_owned()))
        };
        if book.unlearn(&wrong, is_right) {
            tracing::warn!("Somebody who said who is in a chat was somebody else");
            change(&room, |book| {
                book.unlearn(&wrong, is_right);
            })
            .await?;
        }
    }
    Ok(())
}

/// Followed by a person: the identity of theirs that this user accepted, whatever others know.
const ACCEPTED: &str = "nacre.let_in.accepted.";

/// Those of these people whom others in the group, or another device of this user, know as somebody else
/// than the server shows here.
/// Whoever compared pictures with them knows better, and so does whoever asked them.
pub(crate) async fn known_otherwise(
    room: &Room,
    people: Vec<OwnedUserId>,
) -> Result<Vec<OwnedUserId>> {
    let client = room.client();
    let book: Book = load(&client, &key(room)).await?;
    known_otherwise_in(room, &book, people, false).await
}

/// Whether those who say who somebody is agree that it's `now`, or say what they were called `earlier`.
fn is_said_by_all(names: &[&String], now: &String, earlier: &[String]) -> bool {
    let mut others = names.iter().filter(|name| **name != now);
    names.contains(&now) && others.all(|name| earlier.contains(name))
}

/// In a large group somebody is always away, and goes on saying the old name until they're back. So for a question it's
/// enough if whoever invited this user says so, and nobody else whom the user knows says anything different: whoever
/// invites somebody could show them a group that isn't there at all, but nobody in it whom they know.
async fn is_said_by_host(room: &Room, book: &Book, user: &UserId, now: &String) -> Result<bool> {
    let (by_host, others) = book.told_by_host(user, |name| name == now);
    if !by_host {
        return Ok(false);
    }
    let client = room.client();
    for from in others {
        if book.hosts.contains(&from)
            || book.mine.contains(&from)
            || client.get_dm_room(&from).is_some()
            || accepted_as(&client, &from).await?.is_some()
        {
            return Ok(false);
        }
        let identity = client.encryption().get_user_identity(&from).await?;
        if identity.is_some_and(|identity| identity.is_verified()) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn known_otherwise_in(
    room: &Room,
    book: &Book,
    people: Vec<OwnedUserId>,
    to_pass_on: bool,
) -> Result<Vec<OwnedUserId>> {
    let client = room.client();
    let told = crate::own::load(&client).await?;
    let is_any_out = crate::devices::is_any_out(&client).await?;
    let mut otherwise = Vec::new();
    for user in people {
        if user == room.own_user_id() {
            continue;
        }
        // What the user's own device says about them counts more than what the others say.
        let names = match told.get(&user) {
            Some(told) => vec![told],
            // Nobody brings the note up to date any more once one of them was removed.
            None => {
                let counts = |place: &String| !(is_any_out && place == NOTE);
                let all = book.said_by(&user).filter(|(place, _)| counts(place));
                all.map(|(_, name)| name).collect()
            }
        };
        if names.is_empty() {
            continue;
        }
        let encryption = client.encryption();
        let mut identity = encryption.get_user_identity(&user).await?;
        if identity.is_none() {
            // The next thing that is sent would ask for it and go to whoever that is.
            identity = crate::error::soon(encryption.request_user_identity(&user)).await?;
        }
        let Some(identity) = identity.filter(|identity| !identity.is_verified()) else {
            continue;
        };
        let Some(now) = identity.fingerprint() else {
            continue;
        };
        // All of them have to agree. One who helps the server could say that it's right, against those who know
        // better. Somebody may not have heard yet that they have a new one: this device saw the earlier ones.
        if is_said_by_all(&names, &now, &identity.earlier()) {
            continue;
        }
        // To pass a name on, all have to agree.
        let is_asked = !to_pass_on && !told.contains_key(&user);
        if is_asked && is_said_by_host(room, book, &user, &now).await? {
            continue;
        }
        if accepted_as(&client, &user).await? != Some(now) {
            otherwise.push(user);
        }
    }
    Ok(otherwise)
}

/// What this device knows about a group, for another one of the same user.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Known {
    said: Said,
    /// Those whose invitation this user accepted.
    #[serde(default)]
    hosts: BTreeSet<OwnedUserId>,
    /// Those who were just there before the app kept books. That's news only for a device that has none yet:
    /// another one may have looked earlier, and asks about whoever came after that.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    old: BTreeSet<OwnedUserId>,
    /// Whom this user took out lately, on any device. The messages of each of them say so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    out: Vec<Out>,
    #[serde(default, skip_serializing_if = "Refused::is_none")]
    refused: Refused,
}

impl Known {
    /// The device that says so took the server's word for somebody else. What it doesn't have from others
    /// still counts.
    fn without_what_was_heard(&mut self) {
        let words = &mut self.said.words;
        let heard = self.said.heard.take().unwrap_or_default();
        words.inside.retain(|user, _| !heard.contains_key(user));
        let inside = &words.inside;
        words.at.retain(|user, _| inside.contains_key(user));
        words.outside.clear();
        words.gone.clear();
        self.hosts.clear();
        self.out.clear();
        self.said.named = None;
        self.said.pictured = None;
        self.said.heard = Some(By::new());
        self.said.who.clear();
    }
}

/// So many people go into one message to another device.
const PEOPLE_AT_ONCE: usize = 100;

/// What this device knows about a group, in parts that fit into a message. If not `all` of it, then only what
/// the user's others haven't heard from it. With what they have heard once all of these got there.
pub(crate) async fn known(room: &Room, all: bool) -> Result<(Vec<Known>, Told)> {
    settle_host(room).await?;
    let mut book: Book = load(&room.client(), &key(room)).await?;
    if book.words == Words::default() {
        return Ok(Default::default());
    }
    let told = book.told.take().filter(|_| !all);
    if !room.are_members_synced() {
        // Otherwise names of people who never came would be passed on.
        crate::error::soon(room.sync_members()).await?;
    }
    if !book.on_trust.is_empty() {
        book = read_with_care(room).await?;
    }
    book.is_sure(Some(&everyone_there(room).await?));
    let fine = known_as_then(room, &book).await?;
    // Only what it knows without them. Two would go on to confirm to each other what a third one said that was
    // removed since.
    let (_, who) = known_as(room, &book).await?;
    book.in_parts(&fine, who, told.as_ref())
}

/// What this user's devices noted in the account counts only as long as none of them was removed. So a device that has
/// only just signed in takes it in before it removes one, or nobody would tell it any more who is in its groups.
pub(crate) async fn take_in_notes(client: &Client) {
    for room in client.joined_rooms() {
        // Nobody has a say in who is in a chat for two.
        if !matches!(rooms::with_whom(&room).await, Ok(None)) {
            continue;
        }
        if let Err(error) = learn_from(&room, BTreeMap::new(), None).await {
            tracing::warn!("Who is in a group has to be found out without the note: {error}");
        }
    }
}

/// The others have heard that. Whatever changed meanwhile, they hear with the next one.
pub(crate) async fn was_told(room: &Room, told: Told) -> Result<()> {
    change(room, |book| book.told = Some(told)).await?;
    Ok(())
}

/// They hear all of it again.
pub(crate) async fn tell_all_again(room: &Room) -> Result<()> {
    change(room, |book| book.told = None).await?;
    Ok(())
}

impl Book {
    fn in_parts(
        mut self,
        fine: &Fine,
        mut who: Who,
        told: Option<&Told>,
    ) -> Result<(Vec<Known>, Told)> {
        let heard = self.without_doubt(fine);
        let only_heard = |user: &UserId| heard.contains_key(user);
        let often = |all: &BTreeMap<OwnedUserId, u64>, user| all.get(user).copied().unwrap_or(0);
        let all = self.words.inside.keys().chain(self.words.outside.keys());
        let people = all.map(|user| {
            let (inside, outside) = (&self.words.inside, &self.words.outside);
            let numbers = (often(inside, user), often(outside, user), only_heard(user));
            (user.clone(), numbers)
        });
        let for_me = self.all_for_me();
        let out = self.out_to_say(right_now());
        let look = (&self.named, &self.pictured, &self.refused);
        let rest = serde_json::to_vec(&(look, &self.hosts, &out))?;
        let rest = Sha256::digest(rest)[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let people: BTreeMap<_, _> = people.collect();
        who.retain(|user, _| people.contains_key(user));
        let now = Told { people, who, rest };
        let is_news = |(user, numbers): &(&OwnedUserId, &(u64, u64, bool))| {
            told.is_none_or(|told| {
                let name = now.who.get(*user);
                told.people.get(*user) != Some(*numbers) || told.who.get(*user) != name
            })
        };
        let all = now.people.iter().filter(is_news);
        let all: Vec<_> = all.map(|(user, _)| user).collect();
        let mut parts = Vec::new();
        for some in all.chunks(PEOPLE_AT_ONCE) {
            let numbers = |all: &BTreeMap<OwnedUserId, u64>| -> BTreeMap<_, _> {
                let some = some.iter();
                some.filter_map(|user| Some(((*user).clone(), *all.get(*user)?)))
                    .collect()
            };
            let mut part = Known::default();
            let by = some.iter();
            let by = by.filter_map(|user| Some(((*user).clone(), heard.get(*user)?.clone())));
            part.said.heard = Some(by.collect());
            part.said.words = Words {
                inside: numbers(&self.words.inside),
                outside: numbers(&self.words.outside),
                at: numbers(&self.words.at),
                gone: numbers(&self.words.gone),
            };
            let names = some.iter();
            let names =
                names.filter_map(|user| Some(((*user).clone(), now.who.get(*user)?.clone())));
            part.said.who = names.collect();
            part.said.for_me = numbers(&for_me);
            for user in some.iter().copied() {
                if self.only_there(user) {
                    part.old.insert(user.clone());
                }
            }
            parts.push(part);
        }
        // The whole account's contacts are told apart from that.
        if told.is_none_or(|told| told.rest != now.rest) {
            if parts.is_empty() {
                parts.push(Known::default());
            }
            let first = &mut parts[0];
            first.said.named = self.named;
            first.said.pictured = self.pictured;
            first.hosts = self.hosts;
            first.refused = self.refused.clone();
            if !out.is_empty() {
                parts.push(Known {
                    out,
                    ..Known::default()
                });
            }
        }
        Ok((parts, now))
    }
}

/// Those whose word this device took for somebody, if it knows nothing else about them by now. As long as the
/// user hasn't looked at a new identity, the one from before is right. And whoever has a new one, of which the
/// user said that it's still them, goes on to vouch for those they had let in: nobody can read those words any
/// more.
async fn known_as_then(room: &Room, book: &Book) -> Result<Fine> {
    let mut fine = Fine::new();
    for (user, name) in book.through.values().flatten().collect::<BTreeSet<_>>() {
        let identity = room.client().encryption().get_user_identity(user).await?;
        let now = match identity {
            None => Some(name.clone()),
            Some(identity) => {
                let known = identity.known_as();
                known.filter(|known| known == name || identity.earlier().contains(name))
            }
        };
        if let Some(now) = now {
            fine.insert((user.clone(), name.clone()), now);
        }
    }
    Ok(fine)
}

/// Another device of this user knows it.
/// Returns whether that was news.
pub(crate) async fn hear(
    client: &Client,
    room: &RoomId,
    mut known: Known,
    by: &str,
) -> Result<bool> {
    let is_new = crate::own::is_new(client).await?;
    if was_misled(client, &mut known.said).await? {
        tracing::warn!("Another device of this user believed somebody else in a chat");
        known.without_what_was_heard();
    }
    let before: Book = load(client, &key_of(room)).await?;
    let own = client.user_id().map(ToOwned::to_owned);
    let after = change_at(client, room, |book| {
        if let Some(own) = own {
            book.compare_hosts(&mut known, &own, is_new);
        }
        book.hear(known, is_new, right_now(), words_until(), by);
    })
    .await?;
    // Nearly all of them are there, and that's seen right now: the app may be closed for days after this.
    if let Some(room) = client.get_room(room)
        && let Err(error) = read_with_care(&room).await
    {
        tracing::info!("Who is in a chat is looked at later: {error}");
    }
    Ok(after != before)
}

async fn accepted_as(client: &Client, user: &UserId) -> Result<Option<String>> {
    load(client, format!("{ACCEPTED}{user}").as_bytes()).await
}

/// The user looked at this identity and wants to go on.
pub(crate) async fn accept_identity(client: &Client, user: &UserId, name: &str) -> Result<()> {
    save(client, format!("{ACCEPTED}{user}").as_bytes(), &name).await
}

/// The groups with this person hear as whom they're known from now on.
pub(crate) async fn tell_about(client: &Client, user: &UserId) -> Result<()> {
    for room in client.joined_rooms() {
        let book: Book = load(client, &key(&room)).await?;
        if book.words.has(user) {
            tell(&room).await?;
        }
    }
    Ok(())
}

/// Whether whoever gave the group its name, and its picture, can't say so any more because they left or
/// aren't an admin now. Someone new would believe an older one then, so another admin says it.
async fn nobody_says(
    room: &Room,
    book: &Book,
    words: &BTreeMap<OwnedUserId, Signed>,
) -> (bool, bool) {
    let (mut named, mut pictured) = (Vec::new(), Vec::new());
    let own = room.own_user_id();
    for (user, signed) in words {
        // Whoever is out can still have the rights of an admin.
        if *user != *own && !book.words.has(user) {
            continue;
        }
        let Ok(said) = serde_json::from_str::<Said>(&signed.words) else {
            continue;
        };
        if said.named == book.named {
            named.push(user.clone());
        }
        if said.pictured == book.pictured {
            pictured.push(user.clone());
        }
    }
    (
        book.named.is_some() && is_lost(room, StateEventType::RoomName, &named).await,
        book.pictured.is_some() && is_lost(room, StateEventType::RoomAvatar, &pictured).await,
    )
}

/// People in the chat whom only somebody let in who isn't there any more. A device that hasn't read
/// those words by now never will, and would take them for strangers.
async fn left_without_a_word(
    room: &Room,
    book: &Book,
    words: &BTreeMap<OwnedUserId, Signed>,
) -> Result<Vec<OwnedUserId>> {
    let own = room.own_user_id();
    let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let is_there = |user: &UserId| there.iter().any(|member| member.user_id() == user);
    let (mut said_now, mut said_once) = (BTreeSet::new(), BTreeSet::new());
    for (user, signed) in words {
        // Whoever started over since, their words say nothing to anybody any more. Those whom they let in
        // need somebody else who says it.
        let (said, is_read) = match signed.read(room, user).await {
            Some(said) => (said, true),
            None => match serde_json::from_str::<Said>(&signed.words) {
                Ok(said) => (said, false),
                Err(_) => continue,
            },
        };
        let counts = is_read && (*user == *own || (book.words.has(user) && is_there(user)));
        for (one, often) in &said.words.inside {
            // An older count doesn't bring anybody back.
            if book
                .words
                .inside
                .get(one)
                .is_some_and(|known| known <= often && *often <= MOST)
            {
                let all = if counts {
                    &mut said_now
                } else {
                    &mut said_once
                };
                all.insert(one.clone());
            }
        }
    }
    said_once.retain(|one| {
        !said_now.contains(one)
            && *one != *own
            && book.words.has(one)
            && !book.late.contains(one)
            && is_there(one)
    });
    Ok(said_once.into_iter().collect())
}

/// Not all of those who know it say it at once: each one waits a little longer than the one before, and
/// then looks again. Says whether it's this one's turn.
///
/// `alone` are those whom it's about: they don't say it for themselves.
fn is_my_turn(room: &Room, book: &Book, alone: &[OwnedUserId]) -> bool {
    type Since = HashMap<(OwnedUserId, OwnedRoomId), Instant>;
    static SINCE: LazyLock<std::sync::Mutex<Since>> = LazyLock::new(Default::default);
    let own = room.own_user_id();
    // Whoever isn't there any more says nothing. In a large group all the others would be last together.
    let before = book.words.inside.keys().filter(|user| ***user < *own);
    let before = before.filter(|user| book.words.has(user) && !alone.contains(user));
    let wait = ONE_BY_ONE * u32::try_from(before.count().min(MOST_IN_LINE)).unwrap_or(0);
    let place = (own.to_owned(), room.room_id().to_owned());
    let mut since = SINCE.lock().expect("not poisoned");
    let is_new = since.get(&place).is_none_or(|since| {
        // The last time was about something else.
        since.elapsed() > wait + 10 * ONE_BY_ONE
    });
    if !is_new {
        return since
            .get(&place)
            .is_some_and(|since| since.elapsed() >= wait);
    }
    since.insert(place, Instant::now());
    if wait.is_zero() {
        return true;
    }
    let room = room.clone();
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        if let Err(error) = Box::pin(tell(&room)).await {
            tracing::info!("Somebody may be a stranger to the others for now: {error}");
        }
    });
    false
}

/// What this device says once more although it isn't new to the others, for the sake of the number alone for
/// example. Whoever causes that again and again would see each time whether this app is there.
#[derive(Default)]
struct Repeats {
    said: Again,
    /// The user has just done something there. That goes out at once.
    acts: bool,
    /// Whoever waits until it may be said, and says it then. Nobody if the app was locked since.
    waits: Option<WeakClient>,
}

static REPEATS: LazyLock<std::sync::Mutex<HashMap<(OwnedUserId, OwnedRoomId), Repeats>>> =
    LazyLock::new(Default::default);

fn with_repeats<T>(room: &Room, change: impl FnOnce(&mut Repeats) -> T) -> T {
    let place = (room.own_user_id().to_owned(), room.room_id().to_owned());
    let mut all = REPEATS.lock().expect("not poisoned");
    change(all.entry(place).or_default())
}

/// The user let somebody in or took them out, or gave the group a name or a picture.
fn user_acts(room: &Room) {
    with_repeats(room, |one| one.acts = true);
}

/// Whether something that isn't new may be said now. If not, it's said later without anything else that happens.
fn may_say_it_again(room: &Room) -> bool {
    let client = room.client();
    let wait = with_repeats(room, |one| {
        let wait = one.said.wait(Instant::now()).filter(|_| !one.acts)?;
        let is_waiting = one.waits.as_ref().is_some_and(|weak| weak.get().is_some());
        if !is_waiting {
            one.waits = Some(client.downgrade());
        }
        Some((!is_waiting).then_some(wait))
    });
    let Some(begins) = wait else {
        return true;
    };
    if let Some(mut wait) = begins {
        let (client, id) = (client.downgrade(), room.room_id().to_owned());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(wait).await;
                let Some(room) = client.get().and_then(|client| client.get_room(&id)) else {
                    return;
                };
                // Before it's tried: if there's more to wait for, somebody waits anew.
                with_repeats(&room, |one| one.waits = None);
                match Box::pin(tell(&room)).await {
                    Ok(()) => return,
                    Err(error) => tracing::info!("It's said later who is in a group: {error}"),
                }
                wait = Duration::from_secs(15 * 60);
            }
        });
    }
    false
}

/// When something was said lately.
#[derive(Default)]
struct Again(Vec<Instant>);

impl Again {
    const WITHIN: Duration = Duration::from_secs(60 * 60);

    /// How long it has to wait. Nothing if it may be said now.
    fn wait(&mut self, now: Instant) -> Option<Duration> {
        self.0.retain(|at| now - *at < Self::WITHIN);
        let is_enough = self.0.len() >= AGAIN_AN_HOUR;
        is_enough.then(|| Self::WITHIN - (now - self.0[0]))
    }

    fn is_said(&mut self, now: Instant) {
        self.0.push(now);
    }
}

/// None of those who say it may, and this user may.
async fn is_lost(room: &Room, what: StateEventType, say_it: &[OwnedUserId]) -> bool {
    for user in say_it {
        if may_set(room, user, what.clone()).await {
            return false;
        }
    }
    may_set(room, room.own_user_id(), what).await
}

/// Tell the others again and again until the server takes it, or the account is closed.
pub(crate) fn tell_later(active: &Arc<Active>, room: &Room) {
    type Late = BTreeSet<(OwnedUserId, OwnedRoomId)>;
    static LATE: LazyLock<std::sync::Mutex<Late>> = LazyLock::new(Default::default);
    /// So that it can be tried once more after the account was closed in between.
    struct Turn((OwnedUserId, OwnedRoomId));
    impl Drop for Turn {
        fn drop(&mut self) {
            LATE.lock().expect("not poisoned").remove(&self.0);
        }
    }

    let place = (room.own_user_id().to_owned(), room.room_id().to_owned());
    if !LATE.lock().expect("not poisoned").insert(place.clone()) {
        return;
    }
    let (turn, room, mut state) = (Turn(place), room.clone(), active.sync.state());
    let account = Arc::downgrade(active);
    active.spawn(async move {
        let _turn = turn;
        for wait in [15, 30, 60, 120, 300]
            .into_iter()
            .chain(std::iter::repeat(900))
        {
            // At once when the connection is back.
            let back = async {
                while let Some(now) = state.next().await {
                    if matches!(now, matrix_sdk_ui::sync_service::State::Running) {
                        return;
                    }
                }
                std::future::pending().await
            };
            let _ = tokio::time::timeout(Duration::from_secs(wait), back).await;
            let Some(active) = account.upgrade() else {
                return;
            };
            let done = finish_taking_out(&active, &room).await;
            drop(active);
            match done.and(tell(&room).await) {
                Ok(()) => return,
                Err(error) => tracing::info!("The others in a chat still wait for it: {error}"),
            }
        }
    });
}

/// Tell the others in the chat whom this user let in, and the user's own devices what this one knows.
pub(crate) async fn tell(room: &Room) -> Result<()> {
    type Told = HashMap<(OwnedUserId, OwnedRoomId, bool), (Said, Instant)>;
    type Turns = HashMap<(OwnedUserId, OwnedRoomId), Arc<tokio::sync::Mutex<()>>>;
    static TOLD: LazyLock<std::sync::Mutex<Told>> = LazyLock::new(Default::default);

    if room.state() != RoomState::Joined || rooms::with_whom(room).await?.is_some() {
        return Ok(());
    }
    let own = room.own_user_id();
    // Words that hang on the line would arrive after newer ones, and take their place.
    static TURNS: LazyLock<std::sync::Mutex<Turns>> = LazyLock::new(Default::default);
    let turn = {
        let place = (own.to_owned(), room.room_id().to_owned());
        let mut turns = TURNS.lock().expect("not poisoned");
        turns.entry(place).or_default().clone()
    };
    let _turn = turn.lock().await;
    if !room.are_members_synced() {
        let _ = crate::error::soon(room.sync_members()).await;
    }
    settle_host(room).await?;
    let mut book = read_with_care(room).await?;
    // The server can still say no, and then they'd be out for everybody else.
    for user in Asking::all_in(room) {
        if let Some((before, false)) = book.taking_out.get(&user).copied() {
            book.words.gone.remove(&user);
            match before {
                0 => book.words.outside.remove(&user),
                _ => book.words.outside.insert(user, before),
            };
        }
    }
    let there = match room.are_members_synced() {
        true => Some(everyone_there(room).await?),
        false => None,
    };
    book.is_sure(there.as_ref());
    book.words
        .outside
        .retain(|user, _| book.words.inside.contains_key(user));
    let mut words = all_words(room).await?;
    let (name_is_lost, picture_is_lost) = nobody_says(room, &book, &words).await;
    let heard = book.without_doubt(&known_as_then(room, &book).await?);
    let left_alone = left_without_a_word(room, &book, &words).await?;
    let said = match words.remove(own) {
        Some(said) => said.read(room, own).await,
        None => None,
    };
    if said.is_some()
        && let fingerprint @ Some(_) = crate::trust::own_fingerprint(&room.client()).await?
        && book.own_words_of != fingerprint
    {
        change(room, |book| book.own_words_of = fingerprint).await?;
    }
    let (mut names_it, mut pictures_it) = (book.named_here, book.pictured_here);
    book.named_here |= name_is_lost;
    book.pictured_here |= picture_is_lost;
    // What a new device gave the group as a name or a picture isn't believed until the user says that it's
    // theirs. But this one doesn't put an older one in its place.
    let mut of_unclear = (None, None);
    if let Some(said) = &said
        && crate::devices::is_any_unclear(&room.client()).await?
    {
        let now = words_until() + CLOCKS_DIFFER;
        let named = said.named.as_ref().filter(|one| {
            let known = book.named.as_ref();
            let is_newer = known.is_none_or(|known| known.order() < one.order());
            is_newer && one.at <= now && one.is_fine()
        });
        let pictured = said.pictured.as_ref().filter(|one| {
            let known = book.pictured.as_ref();
            let is_newer = known.is_none_or(|known| known.order() < one.order());
            is_newer && one.at <= now && one.picture.is_fine()
        });
        if named.is_some() {
            (names_it, book.named_here) = (false, false);
        }
        if pictured.is_some() {
            (pictures_it, book.pictured_here) = (false, false);
        }
        of_unclear = (named.cloned(), pictured.cloned());
    }
    let mut noted = match own_note(room).await? {
        Some(note) => note.read(room, own).await,
        None => None,
    };
    // Without that it doesn't count for the user's other devices.
    noted = noted.filter(|note| note.heard.is_some());
    if let Some(note) = &mut noted
        && was_misled(&room.client(), note).await?
    {
        noted = None;
    }
    book.words.that_fits(&book.out_here);
    let own_words = book.for_own_devices(noted.as_ref().map(|noted| &noted.words));
    let (mut said, mut noted) = (said.unwrap_or_default(), noted.unwrap_or_default());
    // If this user is an admin again one day, it would count for the others after all.
    let refused = &book.refused;
    let says_refused = refused.take_out_of(&mut said.named, &mut said.pictured);
    let notes_refused = refused.take_out_of(&mut noted.named, &mut noted.pictured);
    let (who, without_devices) = known_as(room, &book).await?;
    change(room, |book| book.knew.extend(without_devices)).await?;
    // What holds only for this user says nothing to the others, unless they have heard it already.
    let own_for_me = book.all_for_me();
    let mut numbers = own_for_me.clone();
    numbers.retain(|user, often| said.words.most(user) < *often);
    let mut for_me = numbers.clone();
    for_me.retain(|user, _| book.is_only_for_me(user) && !left_alone.contains(user));
    // Without a name for their keys it would be left out below, and published again and again.
    let left_alone: Vec<_> = (left_alone.into_iter())
        .filter(|user| who.contains_key(user))
        .collect();
    let says_it_for_them = !left_alone.is_empty() && is_my_turn(room, &book, &left_alone);
    // Someone who starts over is somebody else from then on.
    let is_old = |said: &Who| {
        said.iter()
            .any(|(user, name)| who.get(user).is_some_and(|now| now != name))
    };
    // That somebody was let in or taken out often is nothing new for the others, nor is a name that was given once
    // more. Anybody can go on with that, and each answer to it shows that this app runs.
    let mut is_often = false;
    let is_out_there =
        |user: &UserId| !said.words.has(user) && said.words.outside.contains_key(user);
    let (only_again, taken_out): (Vec<_>, Vec<_>) =
        (book.took_out_since(&said.words)).partition(|user| is_out_there(user));
    let (known_alone, alone): (Vec<_>, Vec<_>) =
        (left_alone.iter().filter(|_| says_it_for_them)).partition(|user| said.words.has(user));
    let calls = |name: &Option<Named>| name.as_ref().map(|one| one.name.clone());
    let shows = |picture: &Option<Pictured>| picture.as_ref().map(|one| one.picture.clone());
    is_often |= !only_again.is_empty()
        || !known_alone.is_empty()
        || book.named_here && said.named != book.named
        || book.pictured_here && said.pictured != book.pictured;
    // Without a number the server could hand out older ones in their place.
    let has_no_number = |said: &Said| said.number == 0 && !said.who.is_empty();
    let mut to_say = is_old(&said.who)
        || has_no_number(&said)
        || says_refused
        || numbers.iter().any(|(user, often)| said.most(user) < *often)
        || book.mine.iter().any(|user| {
            let is_there = book.words.has(user) && who.contains_key(user);
            let unheard = is_there
                && !for_me.contains_key(user)
                && said.words.most(user) < book.words.most(user);
            is_often |= unheard && said.words.has(user);
            (unheard && !said.words.has(user) || is_there && !said.who.contains_key(user))
                && !for_me.contains_key(user)
        })
        // Another device of this user let them in, and this one has written its words over that one's since.
        || book.words.inside.keys().any(|user| {
            let by_a_sibling = !book.by_themselves(user)
                && !book.through.contains_key(user)
                && !book.late.contains(user)
                && !book.only_there(user)
                && !for_me.contains_key(user);
            by_a_sibling && who.contains_key(user) && !said.words.has(user)
        })
        || !alone.is_empty()
        || !taken_out.is_empty()
        || book
            .not_come
            .iter()
            .any(|user| said.words.has(user) && !book.words.has(user))
        || names_it && calls(&said.named) != calls(&book.named)
        || pictures_it && shows(&said.pictured) != shows(&book.pictured);
    let is_repeat = !to_say && is_often;
    to_say = to_say || is_repeat && may_say_it_again(room);
    // A device that hasn't heard yet what the group is called doesn't take that away from the others. It
    // doesn't say it to the group either.
    let named = of_unclear.0.or_else(|| book.named.clone());
    let pictured = of_unclear.1.or_else(|| book.pictured.clone());
    if !crate::devices::is_any_out(&room.client()).await? {
        book.named = book.named.or_else(|| noted.named.clone());
        book.pictured = book.pictured.or_else(|| noted.pictured.clone());
    }
    let known_look = (named.is_none() || noted.named == book.named)
        && (pictured.is_none() || noted.pictured == book.pictured);
    // Their keys can have come after the first look, and once whoever let them in is gone, only the note says who
    // they are.
    let knows_more = who.keys().any(|user| !noted.who.contains_key(user));
    let to_note = is_old(&noted.who)
        || has_no_number(&noted)
        || notes_refused
        || knows_more
        || own_for_me
            .iter()
            .any(|(user, often)| noted.for_me.get(user) != Some(often))
        || !noted.words.covers(&own_words)
        || !noted.words.knows_when(&own_words)
        || !known_look;
    if there.is_none() && (to_say || to_note) {
        // Names of people who never came would be passed on. This is tried again.
        return Err(Error::new(
            "offline",
            "Who is in this group isn’t known yet.",
        ));
    }
    let to_own = Said {
        heard: Some(heard),
        for_me: own_for_me,
        words: own_words,
        who,
        named: book.named,
        pictured: book.pictured,
        number: 0,
    };
    // Whom this device doesn't know by their keys, it knows only from the server. The others would take
    // its word for whomever the server shows them under that address.
    let mut to_others = Said {
        words: book.words,
        heard: None,
        for_me: numbers,
        named,
        pictured,
        ..to_own.clone()
    };
    // That somebody is out can be said of anybody.
    let outside = to_others.words.outside.clone();
    to_others.words.inside.retain(|user, often| {
        let is_out = outside.get(user).is_some_and(|out| out >= often);
        if for_me.contains_key(user) {
            return false;
        }
        user == own || is_out || to_own.who.contains_key(user)
    });
    let Words {
        inside,
        outside,
        at,
        gone: _,
    } = &mut to_others.words;
    at.retain(|user, _| {
        (inside.contains_key(user) || outside.contains_key(user)) && !for_me.contains_key(user)
    });
    to_others.who.retain(|user, _| !for_me.contains_key(user));

    // Also if the server doesn't take the words for all, because this user may not say anything there.
    let told = tell_own_devices(room).await;
    // Whoever had one of the user's devices can have taken the last number of all.
    let latest = words_until() + CLOCKS_DIFFER;
    let last = [said.number, noted.number].map(|last| if last > latest { 0 } else { last });
    let mut noted = Ok(());
    // They also hear it first. Only the note says who let somebody in whom this user knows by others' word.
    for (due, to_all) in [(to_note, false), (to_say, true)] {
        let now = if to_all { &to_others } else { &to_own };
        let place = (own.to_owned(), room.room_id().to_owned(), to_all);
        let just_told = TOLD
            .lock()
            .expect("not poisoned")
            .get(&place)
            .is_some_and(|(told, at)| told == now && at.elapsed() < SEND_AGAIN);
        if !due || just_told {
            continue;
        }
        let last = if to_all { last[0] } else { last[1] };
        let numbered = Said {
            number: right_now().max(last.saturating_add(1)),
            ..now.clone()
        };
        let words = serde_json::to_string(&numbered)?;
        let encryption = room.client().encryption();
        // Until this device is approved, nobody would believe it.
        let Some(signature) = encryption.sign_words(room.room_id(), &words).await else {
            return Ok(());
        };
        let content = json!({ "words": words, "signature": signature });
        if to_all {
            crate::error::soon(room.send_state_event_raw(PEOPLE, own.as_str(), content)).await?;
            with_repeats(room, |one| {
                if is_repeat && !one.acts {
                    one.said.is_said(Instant::now());
                }
                one.acts = false;
            });
        } else {
            let content = Raw::new(&content)?.cast_unchecked();
            let kind = RoomAccountDataEventType::from(PEOPLE);
            noted = crate::error::soon(room.set_account_data_raw(kind, content))
                .await
                .map(drop);
            if noted.is_err() {
                continue;
            }
        }
        TOLD.lock()
            .expect("not poisoned")
            .insert(place, (now.clone(), Instant::now()));
    }
    noted.and(told)
}

/// Once a device of this user was removed, the others don't believe the signed words any more, so they hear it
/// encrypted. Nor does it count what the server says that they know: whoever has the removed one could sign
/// that everybody knows everything. This device may not know of the removal, if it's the one that was taken back.
async fn tell_own_devices(room: &Room) -> Result<()> {
    let client = room.client();
    if known(room, false).await?.0.is_empty() {
        return Ok(());
    }
    crate::own::tell_about_group(&client, room.room_id()).await
}

impl Engine {
    /// Whoever comes, goes or lets somebody in changes who belongs in a chat.
    pub(crate) fn watch_people(&self, active: &Arc<Active>) {
        let (changed, mut changes) = tokio::sync::mpsc::unbounded_channel::<OwnedRoomId>();
        let _ = active.people_changed.set(changed.clone());
        let tell = changed.clone();
        active
            .client
            .add_event_handler(move |event: AnySyncStateEvent, room: Room| {
                let changed = tell.clone();
                async move {
                    // They could be there again before anyone looks at who is in the chat.
                    if let AnySyncStateEvent::RoomMember(SyncStateEvent::Original(event)) = &event
                        && [MembershipState::Leave, MembershipState::Ban]
                            .contains(&event.content.membership)
                    {
                        let time = event.origin_server_ts.get().into();
                        if let Err(error) = left(&room, &event.state_key, &event.sender, time).await
                        {
                            tracing::warn!("It isn't noted who left a chat: {error}");
                        }
                    }
                    let kind = event.event_type().to_string();
                    // Who may name a group, or take somebody out, decides what their words say. See `name_of_roles`.
                    let kinds = [
                        PEOPLE,
                        "m.room.member",
                        "m.room.power_levels",
                        "m.room.name",
                        "m.room.avatar",
                    ];
                    if kinds.contains(&&*kind) {
                        let _ = changed.send(room.room_id().to_owned());
                    }
                }
            });
        let tell = changed.clone();
        active.client.add_event_handler(
            move |event: Raw<AnySyncTimelineEvent>, info: Option<EncryptionInfo>, room: Room| {
                let changed = tell.clone();
                async move {
                    match read_who_is_out(&room, &event, info.as_ref()).await {
                        Ok(false) => (),
                        Ok(true) => drop(changed.send(room.room_id().to_owned())),
                        Err(error) => tracing::warn!("It isn't noted who is out: {error}"),
                    }
                }
            },
        );
        let tell = changed.clone();
        active
            .client
            .add_event_handler(move |event: AnyRoomAccountDataEvent, room: Room| {
                let changed = tell.clone();
                async move {
                    if event.event_type().to_string() == PEOPLE {
                        let _ = changed.send(room.room_id().to_owned());
                    }
                }
            });
        let tell = changed.clone();
        let direct = active
            .client
            .subscribe_to_custom_to_device_messages(vec![OUT.into()]);
        let account = Arc::downgrade(active);
        active.spawn(async move {
            let mut direct = pin!(direct);
            while let Some(message) = direct.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let Ok(Some(Direct { room, out, others })) = message.raw.get_field("content")
                else {
                    continue;
                };
                let room = active.client.get_room(&room);
                let Some((room, info)) = room.zip(message.encryption_info) else {
                    continue;
                };
                if room.state() != RoomState::Joined {
                    continue;
                }
                let all = std::iter::once(out).chain(others).collect();
                match note_who_is_out(&room, all, &info, there()).await {
                    Ok(false) => (),
                    Ok(true) => drop(tell.send(room.room_id().to_owned())),
                    Err(error) => tracing::warn!("It isn't noted who is out: {error}"),
                }
            }
        });
        // What this device couldn't tell before it was closed.
        for room in active.client.joined_rooms() {
            let _ = changed.send(room.room_id().to_owned());
        }

        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            // Kept, so that this goes on when the handlers are gone.
            let _changed = changed;
            let mut before: HashMap<OwnedRoomId, Vec<OwnedUserId>> = HashMap::new();
            while let Some(first) = changes.recv().await {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let mut rooms = BTreeSet::from([first]);
                while let Ok(more) = changes.try_recv() {
                    rooms.insert(more);
                }
                for id in rooms {
                    let Some(active) = weak.upgrade() else { return };
                    let Some(room) = active.client.get_room(&id) else {
                        continue;
                    };
                    engine.look_at_people(&active, &room, &mut before).await;
                }
            }
        });
    }

    async fn look_at_people(
        &self,
        active: &Arc<Active>,
        room: &Room,
        before: &mut HashMap<OwnedRoomId, Vec<OwnedUserId>>,
    ) {
        if room.state() != RoomState::Joined || is_for_two(room).await {
            return;
        }
        if let Err(error) = finish_taking_out(active, room).await {
            tracing::warn!("Somebody isn't out of a chat yet: {error}");
            tell_later(active, room);
        }
        let looks = async || (name(room).await, picture(room, None).await);
        let looked = looks().await;
        let now = async {
            let book: Book = load(&room.client(), &key(room)).await?;
            if book.from_before {
                // The longer this waits, the longer the server can add somebody who was never there.
                crate::error::soon(room.sync_members()).await?;
            }
            learn(room).await?;
            if let Err(error) = rooms::put_right(room).await {
                tracing::warn!("A group isn't set up as it should be: {error}");
            }
            if looks().await != looked {
                self.emit("rooms.list", rooms::room_list(active).await?);
                self.emit("trust.identities", json!({ "people": [] }));
            }
            match tell(room).await {
                // An app from before made the group, and no admin has a new one yet.
                Err(error) if error.code == "forbidden" => {
                    tracing::warn!("This user can't say whom they let in: {error}");
                }
                // Whoever has come without being let in is a stranger all the same.
                Err(error) => {
                    tracing::warn!("The others don't know yet whom this user let in: {error}");
                    tell_later(active, room);
                }
                Ok(()) => (),
            }
            let mut now = strangers(room).await?;
            let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
            let there = there.iter().map(|member| member.user_id().to_owned());
            now.extend(known_otherwise(room, there.collect()).await?);
            Ok::<_, Error>(now)
        };
        let now = match now.await {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!("Who belongs in a chat isn't settled yet: {error}");
                tell_later(active, room);
                return;
            }
        };
        let last = before.remove(room.room_id()).unwrap_or_default();
        if last != now {
            self.look_at_call(active, room).await;
            self.emit("trust.identities", json!({ "people": now }));
        }
        for known in last.iter().filter(|user| !now.contains(user)) {
            self.send_refused(active, Some(known)).await;
        }
        if !now.is_empty() {
            before.insert(room.room_id().to_owned(), now);
        }
    }

    /// The user says that these people belong in the chat, though nobody else does.
    pub(crate) async fn they_belong(
        &self,
        active: &Arc<Active>,
        room: &Room,
        people: Vec<OwnedUserId>,
    ) -> Result<()> {
        // After a new start nobody can read any more whom this user had let in. So they say it once more.
        let words = all_words(room).await?;
        let own = room.own_user_id();
        let is_lost = match words.get(own) {
            // Without that the server has put something else there, and this user's yes would count for everybody.
            Some(words) => {
                let book: Book = load(&room.client(), &key(room)).await?;
                let now = crate::trust::own_fingerprint(&room.client()).await?;
                words.read(room, own).await.is_none()
                    && (book.own_words_of.is_none() || book.own_words_of != now)
                    && crate::trust::has_started_over(&room.client()).await?
            }
            None => false,
        };
        change(room, |book| {
            for user in &people {
                book.they_belong(user, is_lost);
            }
            book.settle();
        })
        .await?;
        self.emit("trust.identities", json!({ "people": people }));
        let (engine, account, room) = (self.clone(), Arc::downgrade(active), room.clone());
        active.spawn(async move {
            let Some(active) = account.upgrade() else {
                return;
            };
            for user in &people {
                engine.send_refused(&active, Some(user)).await;
            }
            if let Err(error) = tell(&room).await {
                tracing::warn!(
                    "The user's other devices don't know yet who belongs in a chat: {error}"
                );
            }
        });
        Ok(())
    }
}

/// Why nothing is sent to a chat with such people in it.
pub(crate) fn error(strangers: &[OwnedUserId]) -> Error {
    let names: Vec<_> = strangers.iter().map(ToString::to_string).collect();
    Error::new(
        "not_let_in",
        format!(
            "Not sent: nobody you know says that {} belongs in this group.",
            names.join(", ")
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use matrix_sdk::ruma::{OwnedUserId, UserId, user_id};
    use serde_json::json;

    use super::{
        Again, Book, By, CLOCKS_DIFFER, Duration, Instant, Known, MOST, MOST_OUT, Named, Out,
        Pictured, Refused, Said, Who, Words,
    };
    use crate::names::Picture;

    #[test]
    fn a_number_alone_is_said_three_times_an_hour() {
        let (mut said, start) = (Again::default(), Instant::now());
        let after = |minutes: u64| start + Duration::from_secs(60 * minutes);
        for minutes in [0, 1, 10] {
            assert_eq!(said.wait(after(minutes)), None);
            // What couldn't be sent doesn't count.
            assert_eq!(said.wait(after(minutes)), None);
            said.is_said(after(minutes));
        }
        assert_eq!(said.wait(after(20)), Some(Duration::from_secs(40 * 60)));
        assert_eq!(said.wait(after(60)), None);
        said.is_said(after(60));
        assert_eq!(said.wait(after(60)), Some(Duration::from_secs(60)));
    }

    #[test]
    fn older_words_dont_take_away_as_whom_somebody_knows_the_others() {
        let (ann, eve) = ("@ann:x", user_id!("@eve:x"));
        let key = || "her key".to_owned();
        let who = |name: &str| Who::from([(eve.to_owned(), name.to_owned())]);
        let mut book = Book::default();
        book.words.let_in(eve);
        // Without a number, from an app from before. None of them takes her away.
        book.knows_as(ann, who("right"), key(), 0, "b".to_owned());
        book.knows_as(ann, Who::new(), key(), 0, "c".to_owned());
        assert_eq!(book.who[ann], who("right"));
        book.knows_as(ann, who("right"), key(), 20, "b".to_owned());
        book.knows_as(ann, Who::new(), key(), 0, "z".to_owned());
        assert_eq!(book.who[ann], who("right"));
        // From before Eve came, or from before she began anew. The server hands it out once more.
        book.knows_as(ann, Who::new(), key(), 10, "a".to_owned());
        assert_eq!(book.who[ann], who("right"));
        // Two with one number: the same one for everybody.
        book.knows_as(ann, who("other"), key(), 20, "a".to_owned());
        assert_eq!(book.who[ann], who("right"));
        book.knows_as(ann, Who::new(), key(), 21, "a".to_owned());
        assert_eq!(book.who[ann], Who::new());
        // Somebody who had her device can't speak for her once she has started over.
        book.knows_as(ann, who("false"), key(), u64::MAX, "a".to_owned());
        book.knows_as(ann, who("right"), "new".to_owned(), 22, "a".to_owned());
        assert_eq!(book.who[ann], who("right"));
        // The number goes with the words.
        let said = Said {
            number: 7,
            ..Said::default()
        };
        let text = serde_json::to_string(&said).unwrap();
        assert_eq!(serde_json::from_str::<Said>(&text).unwrap().number, 7);
        assert!(
            !serde_json::to_string(&Said::default())
                .unwrap()
                .contains("number")
        );
    }

    /// Those who named her may go, and the server chooses when each of us hears of it.
    #[test]
    fn the_word_of_somebody_who_is_still_there_counts_whenever_it_comes() {
        let (ann, dan) = (user_id!("@ann:x"), user_id!("@dan:x"));
        let xena = user_id!("@xena:x");
        let there = BTreeSet::from([dan.to_owned()]);
        let by = |user: &UserId| {
            By::from([(
                xena.to_owned(),
                Who::from([(user.to_owned(), "key".to_owned())]),
            )])
        };
        let words = || {
            let mut words = Words::default();
            words.let_in(xena);
            words
        };
        for dan_is_first in [true, false] {
            let mut book = Book::default();
            book.words.let_in(ann);
            book.words.let_in(dan);
            book.take_in(&words(), &by(ann));
            if dan_is_first {
                book.take_in(&words(), &by(dan));
            }
            book.words.put_out(ann);
            book.forget_who_never_came(&there);
            if !dan_is_first {
                assert!(!book.words.has(xena));
                book.take_in(&words(), &by(dan));
            }
            book.forget_who_never_came(&there);
            assert!(book.words.has(xena), "{dan_is_first}");
        }
    }

    #[test]
    fn whoever_went_is_out_until_somebody_lets_them_in_again() {
        let eve = user_id!("@eve:x");
        let mut anns = Words::default();
        assert!(!anns.has(eve));
        anns.let_in(eve);
        let old = anns.clone();
        let mut bens = Words::default();
        bens.take_in(&old);
        assert!(bens.has(eve));

        bens.put_out(eve);
        assert!(!bens.has(eve));
        // The word from before, once more.
        bens.take_in(&old);
        assert!(!bens.has(eve));

        let mut zoes = old.clone();
        zoes.take_in(&bens);
        assert!(!zoes.has(eve));

        anns.put_out(eve);
        anns.let_in(eve);
        for all in [&mut bens, &mut zoes] {
            all.take_in(&anns);
            assert!(all.has(eve));
            assert!(all.covers(&anns));
        }
        assert!(!old.covers(&anns));
    }

    /// The news of both can come at once, and in any order.
    #[test]
    fn leaving_counts_only_until_somebody_lets_them_in_again() {
        let eve = user_id!("@eve:x");
        let mut anns = Words::default();
        anns.let_in(eve);
        let first = anns.at[eve];
        let mut bens = anns.clone();
        // Ann doesn't know yet that Eve left.
        anns.let_in_again(eve, Some(first + 5_000), 0);
        assert!(anns.at[eve] >= first + 5_001);
        anns.let_in_again(eve, Some(u64::MAX), 0);
        assert!(anns.at[eve] <= first + 20_000);
        anns.at.insert(eve.to_owned(), first + 60_000);

        let mut zoes = bens.clone();
        bens.left_at(eve, first + 30_000);
        assert!(!bens.has(eve));
        bens.take_in(&anns);
        assert!(bens.has(eve));
        zoes.take_in(&anns);
        zoes.left_at(eve, first + 30_000);
        assert!(zoes.has(eve));
        assert_eq!(bens.at, zoes.at);

        bens.left_at(eve, first + 90_000);
        assert!(!bens.has(eve));
    }

    #[test]
    fn nobody_stays_in_because_of_what_was_said_ahead_of_time() {
        let (eve, mallory, now) = (user_id!("@eve:x"), user_id!("@mallory:x"), 100_000_000);
        let mut anns = Words::default();
        for user in [eve, mallory] {
            anns.let_in(user);
            anns.at.insert(user.to_owned(), now);
        }
        // Mallory says that both were let in once more, and tomorrow at that.
        let mut ahead = Words::default();
        for user in [eve, mallory] {
            ahead.inside.insert(user.to_owned(), 5);
            ahead.at.insert(user.to_owned(), now + 86_400_000);
        }
        anns.take_in(&ahead.said_by(mallory, now));
        assert_eq!(anns.inside[eve], 5);
        assert_eq!(anns.inside[mallory], 1);
        for user in [eve, mallory] {
            anns.left_at(user, now + 60_000);
            assert!(!anns.has(user), "{user}");
        }
    }

    #[test]
    fn nobody_can_be_shut_out_for_good() {
        let eve: OwnedUserId = user_id!("@eve:x").to_owned();
        let mut book = Words::default();
        let mut too_often = Words::default();
        too_often.inside.insert(eve.clone(), MOST + 1);
        too_often.outside.insert(eve.clone(), u64::MAX);
        book.take_in(&too_often);
        book.out_after(&eve, u64::MAX);
        assert_eq!(book, Words::default());
        too_often.outside.insert(eve.clone(), MOST);
        book.take_in(&too_often);
        assert!(!book.has(&eve));
        // The user says once that she belongs there.
        book.let_in(&eve);
        book.take_in(&too_often);
        book.out_after(&eve, MOST);
        assert!(book.has(&eve));
    }

    /// Mallory says that Eve was let in a million times, and Eve was taken out after that. What counts doesn't
    /// hang on who has heard what first.
    #[test]
    fn large_numbers_count_the_same_for_everybody() {
        let eve: OwnedUserId = user_id!("@eve:x").to_owned();
        let mut hers = Words::default();
        hers.inside.insert(eve.clone(), 1_000_001);
        for is_back in [false, true] {
            let mut doras = Words::default();
            doras.take_in(&hers);
            doras.put_out(&eve);
            let mut anns = Words::default();
            anns.let_in(&eve);
            if is_back {
                anns.take_in(&doras);
                anns.let_in_again(&eve, None, 0);
            }
            let words = [&hers, &doras, &anns];
            for order in [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ] {
                let mut zoes = Words::default();
                for one in order {
                    zoes.take_in(words[one]);
                }
                assert_eq!(zoes.has(&eve), is_back, "{order:?}");
            }
        }
    }

    /// Mallory named Eve while Eve wasn't there, and is out.
    #[test]
    fn whoever_never_came_goes_with_the_one_who_named_them() {
        let [ann, mallory, eve] =
            ["@ann:x", "@mallory:x", "@eve:x"].map(|id| UserId::parse(id).unwrap());
        let own = user_id!("@me:x");
        let mut book = Book::default();
        for user in [&ann, &mallory] {
            book.words.let_in(user);
            book.mine.insert(user.clone());
        }
        let mut hers = Words::default();
        hers.let_in(&eve);
        let by_mallory = Who::from([(mallory.clone(), "hers".to_owned())]);
        book.take_in(&hers, &[(eve.clone(), by_mallory.clone())].into());
        // This user's other device let in somebody who hasn't come yet, and says whom it has believed.
        let zoe = UserId::parse("@zoe:x").unwrap();
        let mut its = Words::default();
        its.let_in(&zoe);
        book.take_in(&its, &[(zoe.clone(), by_mallory)].into());
        book.awaited.insert(zoe.clone());
        let there = BTreeSet::from([own.to_owned(), ann.clone()]);
        book.forget_who_never_came(&there);
        assert!(book.words.has(&eve), "Mallory still counts");
        let mut said = book.clone();
        said.is_sure(Some(&there));
        assert!(
            !said.words.has(&eve),
            "she isn't passed on before she comes"
        );
        assert!([&ann, &mallory, &zoe].iter().all(|one| said.words.has(one)));
        book.words.put_out(&mallory);
        let mut later = book.clone();
        book.forget_who_never_came(&there);
        assert!(!book.words.has(&eve) && book.words.has(&ann) && book.words.has(&zoe));
        // If Eve was there already, she stays.
        later.forget_who_never_came(&there.into_iter().chain([eve.clone()]).collect());
        assert!(later.words.has(&eve));
    }

    /// The person who invited this user may not take people out, or name the group.
    #[test]
    fn what_only_the_host_says_isnt_passed_on() {
        let ann = user_id!("@ann:x").to_owned();
        let mut book = Book::default();
        // She was out before, and somebody let her in again.
        book.words.let_in(&ann);
        book.words.put_out(&ann);
        book.words.let_in(&ann);
        book.words.put_out(&ann);
        book.is_unsure(&ann, 1);
        book.named = Some(Named {
            name: "Board".to_owned(),
            at: 5,
        });
        book.named_unsure = true;
        let is_passed_on = |book: &Book| {
            let mut said = book.clone();
            said.is_sure(None);
            assert!(said.named.is_none());
            !said.words.has(&ann)
        };
        assert!(!is_passed_on(&book));
        // An admin's words from the first time change nothing.
        book.is_sure_if(&ann, |words| words.out_after(&ann, 1));
        assert!(!is_passed_on(&book));
        book.is_sure_if(&ann, |words| words.out_after(&ann, 2));
        assert!(is_passed_on(&book));

        for (known, is_unsure, at, may, counts) in [
            (None, false, 5, false, true),
            (Some(4), false, 5, false, false),
            (Some(4), true, 5, false, true),
            (Some(4), false, 5, true, true),
            (Some(9), true, 5, true, true),
            (Some(9), false, 5, true, false),
        ] {
            assert_eq!(super::counts_more(known, is_unsure, at, may), counts);
        }
    }

    #[test]
    fn words_about_those_who_are_out_have_an_end() {
        let mut words = Words::default();
        for number in 0..1000 {
            let user = UserId::parse(format!("@{number:0200}:x")).unwrap();
            words.let_in(&user);
            if number > 0 {
                words.put_out(&user);
            }
        }
        words.that_fits(&Default::default());
        assert!(words.outside.len() < 100 && words.inside.len() == words.outside.len() + 1);
        assert!(words.has(&UserId::parse(format!("@{:0200}:x", 0)).unwrap()));
        assert_eq!(words.at.len(), words.inside.len());
    }

    /// Carol was away when Alice let Eve in again. She hears that before she hears that Eve is back.
    #[test]
    fn an_old_list_puts_nobody_out() {
        let eve = user_id!("@eve:x");
        let (first, second) = (super::right_now() - 60_000, super::right_now() + 30_000);
        let mut alices = Words::default();
        alices.let_in(eve);
        let mut carols = alices.clone();
        // Whoever says no right away is out, whatever a clock is behind.
        let mut declined = alices.clone();
        declined.left_at(eve, super::right_now() - 1_000);
        assert!(!declined.has(eve));

        alices.at.insert(eve.to_owned(), first - 5_000);
        alices.left_at(eve, first);
        carols.take_in(&alices);
        assert!(!alices.has(eve) && !carols.has(eve));
        alices.let_in_again(eve, Some(first), 0);
        carols.take_in(&alices);
        carols.left_at(eve, first);
        assert!(carols.has(eve), "an old list");
        carols.left_at(eve, second);
        assert!(!carols.has(eve), "a new one");
    }

    #[test]
    fn when_somebody_went_counts_only_with_the_word_that_they_did() {
        let (eve, now) = (user_id!("@eve:x"), super::right_now());
        let mut words = Words::default();
        words.gone.insert(eve.to_owned(), now);
        assert!(words.said_by(user_id!("@mallory:x"), now).gone.is_empty());
    }

    #[test]
    fn nobody_went_tomorrow() {
        let (eve, now) = (user_id!("@eve:x"), super::right_now());
        let mut hers = Words::default();
        hers.outside.insert(eve.to_owned(), 1);
        hers.gone.insert(eve.to_owned(), u64::MAX / 2);
        let mut anns = Words::default();
        anns.let_in(eve);
        anns.take_in(&hers.said_by(user_id!("@mallory:x"), now));
        assert!(!anns.has(eve) && anns.gone[eve] <= now + super::CLOCKS_DIFFER);
        anns.let_in_again(eve, None, 0);
        let mut bens = Words::default();
        bens.take_in(&anns.said_by(user_id!("@ann:x"), now + 60_000));
        assert!(bens.has(eve));
    }

    /// Eve left and Ben let her in again. The server holds that back from Ann, who takes her out, and hands
    /// it out later.
    #[test]
    fn an_old_word_brings_nobody_back() {
        let eve = user_id!("@eve:x");
        let now = super::right_now();
        let mut anns = Words::default();
        anns.let_in(eve);
        anns.at.insert(eve.to_owned(), now - 90_000);
        let mut bens = anns.clone();
        bens.left_at(eve, now - 60_000);
        bens.let_in_again(eve, Some(now - 60_000), 0);
        bens.at.insert(eve.to_owned(), now - 59_000);

        let mut heard_before = anns.clone();
        heard_before.take_in(&bens);
        for words in [&mut anns, &mut heard_before] {
            words.left_at(eve, now - 30_000);
            words.went(eve, now - 30_000);
            words.take_in(&bens);
            assert!(!words.has(eve));
            // Whoever knows only the numbers goes by them.
            let mut others = bens.clone();
            others.take_in(words);
            assert!(!others.has(eve));
            // Somebody lets her in again after that.
            words.let_in(eve);
            assert!(words.has(eve) && words.at[eve] > now - 30_000);
            others.take_in(words);
            assert!(others.has(eve));
        }
        assert_eq!(anns, heard_before);

        // Carol hears of the removal only from what Ann signed, and of Ben's word after that.
        let mut anns = anns.clone();
        (anns.inside, anns.outside) = [1, 1].map(|often| [(eve.to_owned(), often)].into()).into();
        anns.at.insert(eve.to_owned(), now - 90_000);
        let said = super::Said {
            words: anns.clone(),
            ..Default::default()
        };
        let signed = serde_json::to_string(&said).unwrap();
        let said: super::Said = serde_json::from_str(&signed).unwrap();
        assert_eq!(said.words, anns);
        let mut carols = Words::default();
        carols.take_in(&said.words);
        carols.take_in(&bens);
        assert!(!carols.has(eve));
        // Without a removal there's nothing about it.
        let signed = serde_json::to_string(&super::Said {
            words: bens.clone(),
            ..Default::default()
        });
        assert!(!signed.unwrap().contains("gone"));
    }

    /// Ben wasn't there when Ann let Eve in for the second time and put her out again.
    #[test]
    fn whoever_lets_somebody_in_uses_a_new_number() {
        let eve = user_id!("@eve:x");
        let mut anns = Words::default();
        anns.let_in(eve);
        let mut bens = anns.clone();
        for _ in 0..2 {
            anns.put_out(eve);
            anns.let_in(eve);
        }
        anns.put_out(eve);
        let mut without = bens.clone();
        without.let_in_again(eve, None, 0);
        bens.let_in_again(eve, None, anns.most(eve));
        let has = |theirs: &Words| {
            let mut now = anns.clone();
            now.take_in(theirs);
            now.has(eve)
        };
        assert!(has(&bens));
        assert!(!has(&without));
        // Nobody can use the numbers up.
        bens.let_in_again(eve, None, u64::MAX);
        bens.let_in_again(eve, None, u64::MAX);
        assert!(bens.has(eve) && bens.most(eve) <= MOST + 2);
    }

    /// Ann left and said so. Later somebody lets her in again, and her old words still stand there.
    #[test]
    fn what_somebody_said_as_they_left_doesnt_keep_them_out() {
        let ann = user_id!("@ann:x");
        let mut anns = Words::default();
        anns.inside.insert(ann.to_owned(), 1);
        anns.outside.insert(ann.to_owned(), 1);
        let mut bens = Words::default();
        bens.let_in(ann);
        bens.take_in(&anns.said_by(ann, super::right_now()));
        assert!(bens.has(ann));
    }

    #[test]
    fn whoever_left_lets_nobody_in_after_that() {
        let (eve, dora, now) = (user_id!("@eve:x"), user_id!("@dora:x"), super::right_now());
        let mut anns = Words::default();
        for (user, at) in [(eve, now + 1), (dora, now - 60_000)] {
            anns.let_in(user);
            anns.at.insert(user.to_owned(), at);
        }
        assert!(anns.only_until(now));
        assert!(anns.has(dora) && !anns.has(eve));
        assert!(!anns.only_until(now));
    }

    /// Ben took them out, and somebody's phone is off for two months after that.
    #[test]
    fn whoever_was_taken_out_is_named_for_longer_than_the_server_keeps_messages() {
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let now = 1000 * DAY;
        let mut book = Book::default();
        let users: Vec<_> = (0..12)
            .map(|number| UserId::parse(format!("@eve{number}:x")).unwrap())
            .collect();
        for user in &users {
            book.words.let_in(user);
        }
        let signed = book.words.clone();
        assert!(book.took_out_since(&signed).next().is_none());
        for (number, user) in users.iter().enumerate() {
            book.words.put_out(user);
            let days = [10, 60][number % 2] + number as u64;
            let out = super::Out {
                user: user.clone(),
                at: now - days * DAY,
                often: None,
                still: None,
            };
            book.out_here.insert(user.clone(), out);
        }
        assert!(book.took_out_since(&signed).next().is_some());
        assert!(book.took_out_since(&book.words).next().is_none());
        let said = |now| book.out_to_say(now).len();
        assert_eq!(said(now), 6);
        assert_eq!(said(now + 60 * DAY), 5);
        assert_eq!(said(now + 400 * DAY), 0);
        book.words.let_in(&users[0]);
        assert_eq!(book.out_to_say(now).len(), 5);
    }

    /// The server takes 64 KB, and a large group can have had many people who aren't in it any more.
    #[test]
    fn what_is_said_about_former_members_leaves_room_for_the_others() {
        for (inside, before) in [(400, 300), (330, 300), (20, 900)] {
            let mut said = Said::default();
            for number in 0..inside + before {
                let user = format!("@somebody{number:03}:152-67-174-226.sslip.io");
                let user = UserId::parse(user).unwrap();
                said.words.let_in(&user);
                said.words.at.insert(user.clone(), 1_798_761_600_000);
                if number >= inside {
                    said.words.left_at(&user, 1_798_761_600_000);
                    continue;
                }
                said.who.insert(user, "f".repeat(43));
            }
            said.words.that_fits(&Default::default());
            let words = &said.words;
            let there = words.inside.keys().filter(|user| words.has(user)).count();
            assert_eq!(there, inside);
            let words = serde_json::to_string(&said).unwrap();
            let signature = "s".repeat(14_204);
            let event = json!({ "words": words, "signature": signature }).to_string();
            assert!(event.len() < 63_500, "{inside} {before}: {}", event.len());
        }
    }

    /// The server takes 64 KB.
    #[test]
    fn what_is_said_about_four_hundred_people_fits_on_the_server() {
        let mut said = Said::default();
        for number in 0..400 {
            let user = format!("@somebody{number:03}:152-67-174-226.sslip.io");
            let user = UserId::parse(user).unwrap();
            said.words.let_in(&user);
            said.words.put_out(&user);
            said.who.insert(user, "f".repeat(43));
        }
        let words = serde_json::to_string(&said).unwrap();
        assert_eq!(serde_json::from_str::<Said>(&words).unwrap(), said);
        // As long as they are: two keys and four signatures of both kinds.
        let signature = "s".repeat(14_204);
        let event = json!({ "words": words, "signature": signature }).to_string();
        assert!(event.len() < 63_000, "{}", event.len());
    }

    /// A member writes thousands of names into what they sign, and everyone would say them again.
    /// Eve says that she left, on both devices, and the user answers on one of them.
    #[test]
    fn whoever_belongs_there_on_one_device_does_on_the_other() {
        let eve = user_id!("@eve:x").to_owned();
        let now = 1_000_000_000;
        let mut laptop = Book::default();
        laptop.words.let_in(&eve);
        let mut phone = laptop.clone();
        for book in [&mut phone, &mut laptop] {
            book.words.left_at(&eve, now);
            book.said_so.insert(eve.clone());
        }
        phone.words.let_in(&eve);
        phone.settle();
        assert!(phone.stay.contains(&eve) && phone.said_so.is_empty());
        let said = Said {
            words: phone.words.clone(),
            heard: Some(super::By::new()),
            ..Said::default()
        };
        let known = Known {
            said,
            ..Known::default()
        };
        laptop.hear(known, false, now, now, "");
        assert!(laptop.words.has(&eve));
        assert!(laptop.stay.contains(&eve) && laptop.said_so.is_empty());
    }

    /// Eve was taken out. The user says on the phone that she belongs there, and the laptop doesn't pass that on as if
    /// somebody had let her in. Then Bob does.
    #[test]
    fn what_holds_for_one_person_stays_that_on_all_their_devices() {
        let [bob, eve] = ["@bob:x", "@eve:x"].map(|id| UserId::parse(id).unwrap());
        let now = 1_000_000_000;
        let mut laptop = Book::default();
        for user in [&bob, &eve] {
            laptop.words.let_in(user);
            laptop.mine.insert(user.clone());
        }
        laptop.words.put_out(&eve);
        let mut phone = laptop.clone();
        phone.they_belong(&eve, false);
        phone.they_belong(&bob, false);
        assert!(phone.words.has(&eve) && phone.is_only_for_me(&eve) && !phone.is_only_for_me(&bob));
        let (parts, _) = phone
            .clone()
            .in_parts(&super::Fine::new(), Who::new(), None)
            .unwrap();
        for part in parts {
            let part = serde_json::to_string(&part).unwrap();
            laptop.hear(serde_json::from_str(&part).unwrap(), false, now, now, "");
        }
        // The laptop read it in the note before that one came.
        let mut early = phone.clone();
        early.for_me.clear();
        early.mine.clear();
        let before = early.words.clone();
        early.hear_for_me(phone.all_for_me(), &before);
        // Who was taken out again doesn't come back by the same number.
        let mut out = phone.clone();
        out.words.put_out(&eve);
        assert!(!out.is_only_for_me(&eve) && out.all_for_me()[&eve] == 2);
        for book in [&mut phone, &mut laptop, &mut early] {
            assert!(book.words.has(&eve) && book.is_only_for_me(&eve));
            let mut said = book.words.clone();
            said.put_out(&eve);
            said.let_in(&eve);
            let by = Who::from([(bob.clone(), "bob".to_owned())]);
            book.take_in(&said, &super::By::from([(eve.clone(), by)]));
            assert!(book.words.has(&eve) && !book.is_only_for_me(&eve));
        }
        let lost = &mut Book::default();
        lost.they_belong(&eve, true);
        assert!(lost.mine.contains(&eve) && !lost.is_only_for_me(&eve));
    }

    /// The server showed the laptop somebody else as Bob, and that one let Eve in. The user themselves let Dora in.
    #[test]
    fn whom_others_let_in_stays_only_as_good_as_their_word() {
        let [bob, dora, eve] = ["@bob:x", "@dora:x", "@eve:x"].map(|id| UserId::parse(id).unwrap());
        let now = 1_000_000_000;
        let mut laptop = Book::default();
        for user in [&bob, &dora] {
            laptop.words.let_in(user);
            laptop.mine.insert(user.clone());
        }
        let mut said = Words::default();
        said.let_in(&eve);
        let by_bob = Who::from([(bob.clone(), "false".to_owned())]);
        let heard = super::By::from([(eve.clone(), by_bob)]);
        laptop.take_in(&said, &heard);
        let fine = super::Fine::from([((bob.clone(), "false".to_owned()), "false".to_owned())]);
        let known = || {
            laptop
                .clone()
                .in_parts(&fine, Who::new(), None)
                .unwrap()
                .0
                .remove(0)
        };
        assert_eq!(known().said.heard.as_ref(), Some(&heard));

        let mut phone = Book::default();
        phone.hear(known(), false, now, now, "");
        assert!([&bob, &dora, &eve].iter().all(|user| phone.words.has(user)));
        assert_eq!(phone.through, heard);
        assert!(!phone.through.contains_key(&dora));

        // Bob has a new identity, and the user said that it's still him. The others hear it by that one.
        let new = super::Fine::from([((bob.clone(), "false".to_owned()), "new".to_owned())]);
        let by = laptop.clone().without_doubt(&new);
        assert_eq!(by[&eve], Who::from([(bob.clone(), "new".to_owned())]));

        // The phone knows who Bob is.
        let mut phone = Book::default();
        let mut known = known();
        known.without_what_was_heard();
        phone.hear(known, false, now, now, "");
        assert!(phone.words.has(&dora) && !phone.words.has(&eve));

        // The server shows the laptop the right Bob after that. Whom the false one let in isn't passed on in
        // his name.
        let right = super::Fine::from([((bob.clone(), "right".to_owned()), "right".to_owned())]);
        let mut book = laptop.clone();
        assert!(book.without_doubt(&right).is_empty());
        assert!(book.words.has(&dora) && !book.words.has(&eve));
        let (parts, _) = laptop.in_parts(&right, Who::new(), None).unwrap();
        assert!(parts.iter().all(|part| !part.said.words.has(&eve)));
    }

    /// Without that a device doesn't say to the group that somebody belongs there whom another one of the user let in.
    /// It wrote its words over those of the other one, which wrote them anew, and so on.
    #[test]
    fn a_device_hears_from_another_own_one_as_whom_it_knows_somebody() {
        let eve = user_id!("@eve:x").to_owned();
        let mut laptop = Book::default();
        laptop.words.let_in(&eve);
        laptop.mine.insert(eve.clone());
        let fine = super::Fine::new();
        let tells = |who: &str, told: Option<&super::Told>| {
            let who = Who::from([(eve.clone(), who.to_owned())]);
            laptop.clone().in_parts(&fine, who, told).unwrap()
        };
        let (mut parts, told) = tells("eve", None);
        let now = 1_000_000;
        let mut phone = Book::default();
        phone.hear(parts.remove(0), false, now, now, "LAPTOP key");
        assert!(phone.is_known_by_device(&eve, "eve", |_| true));
        assert!(tells("eve", Some(&told)).0.is_empty());

        // Another one is asked for itself, and may not count any more.
        phone.hear(
            tells("new", None).0.remove(0),
            false,
            now,
            now,
            "TABLET key",
        );
        assert!(phone.is_known_by_device(&eve, "eve", |_| true));
        assert!(phone.is_known_by_device(&eve, "new", |_| true));
        assert!(!phone.is_known_by_device(&eve, "new", |mark| mark != "TABLET key"));
        // Nobody else in the group said it, so it isn't passed on, and it's no reason for a doubt.
        assert_eq!(phone.said_by(&eve).count(), 0);

        // The laptop doesn't know it any more.
        let mut parts = laptop
            .clone()
            .in_parts(&fine, Who::new(), Some(&told))
            .unwrap()
            .0;
        phone.hear(parts.remove(0), false, now, now, "LAPTOP key");
        assert!(!phone.is_known_by_device(&eve, "eve", |_| true));
        // It believed somebody else, maybe the wrong one.
        let (mut parts, _) = tells("wrong", None);
        parts[0].without_what_was_heard();
        phone.hear(parts.remove(0), false, now, now, "LAPTOP key");
        assert!(!phone.is_known_by_device(&eve, "wrong", |_| true));
    }

    /// Another device of the user can have been removed a moment ago, or believe the wrong Bob.
    #[test]
    fn what_another_own_device_says_has_its_limits() {
        let eve = user_id!("@eve:x").to_owned();
        let now = 1_000_000;
        let out = |user: &OwnedUserId, at| Out {
            user: user.clone(),
            at,
            often: None,
            still: None,
        };
        let somebody = |one| UserId::parse(format!("@somebody{one}:x")).unwrap();
        let many = (0..MOST_OUT + 5).map(|one| out(&somebody(one), 1));
        let known = Known {
            out: [out(&eve, u64::MAX)].into_iter().chain(many).collect(),
            ..Known::default()
        };
        let mut book = Book::default();
        // One whom the user took out here, before all of those.
        book.out_here.insert(somebody(999), out(&somebody(999), 0));
        book.out_by_hand.insert(somebody(999));
        book.hear(known, false, now, now, "");
        assert_eq!(book.out_here[&eve].at, now);
        assert!(book.out_here.len() <= MOST_OUT && book.out_here.contains_key(&somebody(999)));

        // It went by somebody else's word. Nothing of that counts but whom it knows itself.
        let mut known = Known {
            hosts: [eve.clone()].into(),
            out: vec![out(&eve, 1)],
            ..Known::default()
        };
        known.said.words.let_in(&eve);
        known.said.words.outside.insert(somebody(1), 3);
        known.said.words.gone.insert(somebody(1), 3);
        known.said.named = Some(Named {
            name: "Theirs".to_owned(),
            at: 1,
        });
        known.said.pictured = Some(Pictured {
            picture: Picture::none(),
            at: 1,
        });
        known.without_what_was_heard();
        let Known {
            said, hosts, out, ..
        } = known;
        assert!(said.words.has(&eve));
        assert!(said.words.outside.is_empty() && said.words.gone.is_empty());
        assert!(hosts.is_empty() && out.is_empty());
        assert!(said.named.is_none() && said.pictured.is_none());
    }

    /// What is written down says of each person whether the user knows them only by the word of others.
    #[test]
    fn own_words_say_who_is_only_heard_of() {
        let [ann, bob, eve] = ["@ann:x", "@bob:x", "@eve:x"].map(|id| UserId::parse(id).unwrap());
        let mut said = Said::default();
        for user in [&ann, &bob, &eve] {
            said.words.let_in(user);
        }
        let by = [
            (ann.clone(), "hers".to_owned()),
            (bob.clone(), "his".to_owned()),
        ];
        said.heard = Some([(eve.clone(), by.into())].into());
        let text = serde_json::to_string(&said).unwrap();
        assert!(text.contains(r#"[["@ann:x","hers"],["@bob:x","his"]],",,0.1"]"#));
        let read: Said = serde_json::from_str(&text).unwrap();
        assert_eq!(read, said);

        // Without a name for Bob nobody can tell whose word it was.
        let cut = text.replace(r#",",,0.1"]"#, r#",""]"#);
        for text in [text.replace("0.1", "7"), cut] {
            let mut read: Said = serde_json::from_str(&text).unwrap();
            read.without_nameless();
            assert!(read.words.has(&ann) && !read.words.has(&eve));
        }
        let mut read = read;
        read.heard = None;
        read.without_nameless();
        assert!(!read.words.has(&ann));
    }

    /// Whoever was brought in by a false friend can say of each other that they belong here.
    #[test]
    fn those_whom_one_brought_in_dont_hold_each_other() {
        let [bob, carol, dora, eve, zoe] = ["@bob:x", "@carol:x", "@dora:x", "@eve:x", "@zoe:x"]
            .map(|id| UserId::parse(id).unwrap());
        let mut book = Book::default();
        for user in [&bob, &carol] {
            book.words.let_in(user);
            book.mine.insert(user.clone());
        }
        let mut says = |by: &OwnedUserId, people: &[&OwnedUserId]| {
            let mut words = Words::default();
            let mut all = super::By::new();
            for user in people {
                words.let_in(user);
                all.insert(
                    (*user).clone(),
                    Who::from([(by.clone(), format!("{by} now"))]),
                );
            }
            book.take_in(&words, &all);
        };
        says(&bob, &[&dora, &eve, &zoe]);
        says(&carol, &[&dora]);
        says(&eve, &[&dora, &zoe]);
        says(&zoe, &[&eve]);
        assert!([&dora, &eve, &zoe].iter().all(|user| book.words.has(user)));

        // Bob says it with another key later. That one still counts.
        let wrong = BTreeSet::from([bob.clone()]);
        let mut fine = book.clone();
        assert!(fine.unlearn(&wrong, |_, _| true));
        assert!([&dora, &eve, &zoe].iter().all(|user| fine.words.has(user)));

        // What they said besides goes too, and what others say is read again.
        book.named = Some(Named {
            name: "Theirs".to_owned(),
            at: 1,
        });
        book.pictured = Some(Pictured {
            picture: Picture::none(),
            at: 1,
        });
        book.read.insert("carol".to_owned(), "a hash".to_owned());
        book.partly.insert("carol".to_owned(), "a hash".to_owned());
        assert!(book.unlearn(&wrong, |_, _| false));
        assert!(book.named.is_none() && book.pictured.is_none());
        assert!(book.read.is_empty() && book.partly.is_empty());
        assert!(
            book.words.has(&bob) && book.words.has(&dora),
            "Carol says so as well"
        );
        assert!(!book.words.has(&eve) && !book.words.has(&zoe));

        // Bob was taken out, and Carol let him in again. So he's here by her word alone now.
        for user in [&bob, &carol] {
            book.words.let_in(user);
        }
        book.words.put_out(&bob);
        let mut words = book.words.clone();
        words.let_in(&bob);
        let by_carol = Who::from([(carol.clone(), "hers".to_owned())]);
        book.take_in(&words, &super::By::from([(bob.clone(), by_carol)]));
        assert!(book.words.has(&bob) && !book.by_themselves(&bob));
        assert!(book.unlearn(&BTreeSet::from([carol.clone()]), |_, _| false));
        assert!(!book.words.has(&bob) && book.words.has(&carol));
    }

    /// This user takes Eve out, and the server doesn't answer. Bob takes her out meanwhile, and then the server
    /// says no to this user.
    #[test]
    fn whoever_somebody_else_took_out_as_well_stays_out() {
        let eve = user_id!("@eve:x");
        let mut book = Book::default();
        book.words.let_in(eve);
        book.words.at.insert(eve.to_owned(), 50);
        book.taking_out.insert(eve.to_owned(), (0, false));
        book.words.put_out(eve);
        // That was about the time before this one.
        book.is_out_anyway(eve, |words| words.left_at(eve, 40));
        assert_eq!(book.taking_out[eve], (0, false));
        book.is_out_anyway(eve, |words| words.left_at(eve, 60));
        assert_eq!(book.taking_out[eve], (0, true));
    }

    #[test]
    fn a_large_group_goes_to_an_own_device_in_parts() {
        let now = 1_000_000_000;
        let mut book = Book::default();
        for number in 0..950 {
            let user = UserId::parse(format!("@somebody{number:05}:152-67-174-226.sslip.io"));
            let user = user.unwrap();
            book.words.let_in(&user);
            if number % 3 == 0 {
                book.words.put_out(&user);
            }
        }
        let mut other = Book::default();
        let nobody = super::Fine::new();
        let all = book.words.inside.keys();
        let who: Who = all.map(|user| (user.clone(), "f".repeat(43))).collect();
        let (parts, told) = book.clone().in_parts(&nobody, who.clone(), None).unwrap();
        for part in parts {
            assert!(serde_json::to_string(&part).unwrap().len() < 30_000);
            other.hear(part, false, now, now, "");
        }
        assert_eq!(other.words.inside, book.words.inside);
        assert_eq!(other.words.outside, book.words.outside);
        assert_eq!(other.who[&super::place_of_device("")], who);

        // After that they hear only what is new.
        assert!(
            book.clone()
                .in_parts(&nobody, who.clone(), Some(&told))
                .unwrap()
                .0
                .is_empty()
        );
        let eve = user_id!("@eve:x");
        book.words.let_in(eve);
        let (parts, _) = book.clone().in_parts(&nobody, who, Some(&told)).unwrap();
        assert_eq!(parts.len(), 1);
        assert!(parts[0].said.words.inside.keys().eq([eve]));
    }

    /// An admin gave the group a name, and isn't one any more when somebody comes back who was away.
    #[test]
    fn a_name_that_still_stands_is_from_whoever_gave_it() {
        let [ann, ben] = ["@ann:x", "@ben:x"].map(|id| UserId::parse(id).unwrap());
        let there = json!({
            "sender": ann,
            "origin_server_ts": 1_000_000,
            "content": { "name": "Allotment" },
        });
        let is = |user, says, at| super::is_theirs(&there, user, "name", says, at);
        assert!(is(&ann, "Allotment", 1_000_010));
        assert!(!is(&ann, "Something else", 1_000_010));
        assert!(!is(&ben, "Allotment", 1_000_010));
        // Signed when they weren't an admin any more.
        assert!(!is(&ann, "Allotment", 1_000_001 + CLOCKS_DIFFER));
        assert!(!super::is_theirs(&json!(null), &ann, "name", "", 0));
    }

    /// One who helps the server says that somebody false is right, and Ann knows better.
    #[test]
    fn one_word_doesnt_outweigh_the_others() {
        let [right, wrong] = ["right", "wrong"].map(str::to_owned);
        let agree = super::is_said_by_all;
        assert!(agree(&[&right, &right], &right, &[]));
        assert!(!agree(&[&wrong, &right], &wrong, &[]));
        assert!(!agree(&[&right], &wrong, &[]));
        // Somebody hasn't heard yet that they have a new one, and this device saw the one from before.
        assert!(agree(&[&wrong, &right], &right, &[wrong.clone()]));
        assert!(!agree(&[&wrong], &right, &[wrong.clone()]));
        // However many a dishonest one brings along.
        assert!(!agree(
            &[&wrong, &wrong, &right, &wrong, &wrong],
            &wrong,
            &[]
        ));
    }

    /// Mia has started over, and Max has been away since. Nia has only just come.
    #[test]
    fn whoever_invited_somebody_tells_them_who_the_others_are() {
        let [ann, max, mia] = ["@ann:x", "@max:x", "@mia:x"].map(|id| UserId::parse(id).unwrap());
        let mut book = Book::default();
        for user in [&ann, &max, &mia] {
            book.words.let_in(user);
        }
        for (user, name) in [(&max, "old"), (&ann, "new")] {
            let who = Who::from([(mia.clone(), name.to_owned())]);
            book.who.insert(user.to_string(), who);
        }
        let told = |book: &Book, now: &str| book.told_by_host(&mia, |name| name == now);
        assert_eq!(told(&book, "new"), (false, vec![max.clone()]));
        book.hosts.insert(ann.clone());
        assert_eq!(told(&book, "new"), (true, vec![max]));
        assert_eq!(told(&book, "old"), (false, vec![ann]));
    }

    /// Mia and Max were taken out. Max let Mia in again just before that, and only some have heard of it.
    #[test]
    fn whoever_is_said_to_be_out_long_after_they_came_back_is_out() {
        let [max, mia] = ["@max:x", "@mia:x"].map(|id| UserId::parse(id).unwrap());
        let now = 1_000_000_000;
        let mut book = Book::default();
        book.words.inside.insert(mia.clone(), 2);
        book.words.outside.insert(mia.clone(), 1);
        book.words.at.insert(mia.clone(), now);
        let by_max = Who::from([(max, "his".to_owned())]);
        book.through.insert(mia.clone(), by_max);

        // Whoever says it may not have heard yet that they're back.
        let soon = now + super::HEARD_BY_THEN - 1;
        book.is_still_out(&mia, soon);
        assert!(book.words.has(&mia));
        // The user has let them in.
        let mut own = book.clone();
        own.mine.insert(mia.clone());
        own.through.clear();
        own.is_still_out(&mia, soon + 1);
        assert!(own.words.has(&mia));
        // Once, but it's Max's newer word by which they're here now.
        let mut once = book.clone();
        once.mine.insert(mia.clone());
        // Also once its own note about that came back to it.
        let (parts, _) = once
            .clone()
            .in_parts(&super::Fine::new(), Who::new(), None)
            .unwrap();
        for part in parts {
            once.hear(part, false, now * 2, now * 2, super::NOTE);
        }
        once.is_still_out(&mia, soon + 1);
        assert!(!once.words.has(&mia));

        book.is_still_out(&mia, soon + 1);
        assert!(!book.words.has(&mia));
        // Neither the same word of Max brings them back, nor one that he kept for later.
        let word = |often: u64, at: u64| {
            let mut words = Words::default();
            words.inside.insert(mia.clone(), often);
            words.at.insert(mia.clone(), at);
            words
        };
        for often in [2, 3] {
            book.words.take_in(&word(often, now));
            assert!(!book.words.has(&mia));
        }
        // Somebody who belongs there lets them in after that.
        book.words.take_in(&word(4, now + 1));
        assert!(book.words.has(&mia));
    }

    /// The server keeps the phone's message to itself, and after that Ann writes only on her laptop.
    #[test]
    fn whoever_took_somebody_out_says_so_on_each_of_their_devices() {
        let max = UserId::parse("@max:x").unwrap();
        let now = super::right_now();
        let mut phone = Book::default();
        phone.words.let_in(&max);
        let mut laptop = phone.clone();
        let (_, told) = phone
            .clone()
            .in_parts(&super::Fine::new(), Who::new(), None)
            .unwrap();
        phone.words.put_out(&max);
        let out = super::Out {
            user: max.clone(),
            at: now - 1000,
            often: Some(1),
            still: None,
        };
        phone.out_here.insert(max.clone(), out.clone());
        let (parts, _) = phone
            .in_parts(&super::Fine::new(), Who::new(), Some(&told))
            .unwrap();
        for part in parts {
            let part = serde_json::from_str(&serde_json::to_string(&part).unwrap()).unwrap();
            laptop.hear(part, false, now, now, "PHONE");
        }
        assert_eq!(laptop.out_to_say(now), [out.clone()]);
        // Somebody let them in again since.
        laptop.words.let_in(&max);
        let old = Known {
            out: vec![out],
            ..Known::default()
        };
        laptop.out_here.clear();
        laptop.hear(old, false, now, now, "PHONE");
        assert!(laptop.out_here.is_empty());
    }

    /// The laptop believed somebody whom this device has never seen, and can't pass on who that was.
    #[test]
    fn nobody_passes_on_by_whose_word_they_dont_know() {
        let [bob, eve] = ["@bob:x", "@eve:x"].map(|id| UserId::parse(id).unwrap());
        let mut phone = Book::default();
        phone.words.let_in(&eve);
        let by_bob = Who::from([(bob.clone(), "his".to_owned())]);
        phone.through.insert(eve.clone(), by_bob);
        let (parts, _) = phone
            .clone()
            .in_parts(&super::Fine::new(), Who::new(), None)
            .unwrap();
        assert!(parts.iter().all(|part| part.said.words.inside.is_empty()));

        let mut other = Book::default();
        let mut known = Known::default();
        known.said.words.let_in(&eve);
        known.said.heard = Some([(eve.clone(), Who::new())].into());
        other.hear(known, false, 1_000_000_000, 1_000_000_000, "");
        assert!(!other.words.has(&eve));

        // Later it turns out that Bob was somebody else.
        assert!(phone.unlearn(&[bob].into(), |_, _| false));
        assert!(!phone.words.has(&eve));
    }

    #[test]
    fn an_own_device_says_nothing_about_tomorrow() {
        let ann = user_id!("@ann:x").to_owned();
        let now = 1_000_000_000;
        let known = |name: &str, at: u64| {
            let mut said = Said::default();
            said.heard = Some(super::By::new());
            said.words.inside.insert(ann.clone(), 1);
            said.words.at.insert(ann.clone(), at);
            said.named = Some(Named {
                name: name.to_owned(),
                at,
            });
            Known {
                said,
                ..Known::default()
            }
        };
        let name = |book: &Book| book.named.as_ref().map(|one| one.name.clone());

        let mut book = Book::default();
        book.hear(known("Garden", now), false, now, now, "");
        assert_eq!(name(&book).as_deref(), Some("Garden"));
        book.hear(known("For good", u64::MAX / 2), false, now, now, "");
        assert_eq!(name(&book).as_deref(), Some("Garden"));
        assert!(book.words.at[&ann] <= now + CLOCKS_DIFFER);
        // One that an earlier version took in doesn't stay.
        book.named = known("For good", u64::MAX / 2).said.named;
        book.hear(known("Garden", now + 1), false, now, now, "");
        assert_eq!(name(&book).as_deref(), Some("Garden"));
    }

    #[test]
    fn a_refused_name_leaves_the_one_before() {
        let now = 1_000_000_000;
        let named = |name: &str, at: u64| {
            Some(Named {
                name: name.to_owned(),
                at,
            })
        };
        let refused = || Refused {
            named: [now].into(),
            ..Refused::default()
        };
        let mut here = Book {
            named: named("Boat", now),
            named_here: true,
            named_before: Some(super::Earlier {
                was: named("Crew", 5),
                is_unsure: false,
                waited: Vec::new(),
            }),
            ..Book::default()
        };
        here.read.insert("@ann:x".to_owned(), "words".to_owned());
        here.refuse(refused());
        assert_eq!(here.named, named("Crew", 5));
        assert!(here.named_before.is_none() && !here.named_here && here.read.is_empty());
        // Another one that came since stays.
        here.named = named("Garden", now + 1);
        here.refuse(refused());
        assert_eq!(here.named, named("Garden", now + 1));

        // The user's other device heard of it, and hears that it didn't count.
        let known = |named: Option<Named>, refused: Refused| {
            let mut known = Known {
                refused,
                ..Known::default()
            };
            known.said.named = named;
            known
        };
        let mut laptop = Book {
            named: named("Boat", now),
            ..Book::default()
        };
        laptop.hear(known(named("Crew", 5), refused()), false, now, now, "PHONE");
        assert_eq!(laptop.named, named("Crew", 5));
        // A third one hasn't heard that yet.
        laptop.hear(
            known(named("Boat", now), Refused::default()),
            false,
            now,
            now,
            "TABLET",
        );
        assert_eq!(laptop.named, named("Crew", 5));
    }

    #[test]
    fn whoever_was_taken_out_invites_nobody_into_a_group_they_know() {
        let [ann, eve, own] = ["@ann:x", "@eve:x", "@own:x"].map(|one| UserId::parse(one).unwrap());
        let mut book = Book::default();
        // Nothing is known of it, or only what belongs to this user.
        assert!(!book.knows_better_than(&eve, &own));
        book.words.let_in(&own);
        assert!(!book.knows_better_than(&eve, &own));
        book.words.let_in(&eve);
        assert!(!book.knows_better_than(&eve, &own));
        book.words.put_out(&eve);
        assert!(book.knows_better_than(&eve, &own));
        let mut book = Book::default();
        book.words.let_in(&ann);
        assert!(book.knows_better_than(&eve, &own));
        assert!(!book.knows_better_than(&ann, &own));
    }

    /// The server hides a group from a new laptop, and shows it an invitation into it from somebody else.
    #[test]
    fn a_new_device_brings_nobody_into_a_group_of_the_others() {
        let [ann, eve, own] = ["@ann:x", "@eve:x", "@own:x"].map(|one| UserId::parse(one).unwrap());
        let known = |user: &OwnedUserId, hosts: bool| {
            let mut known = Known::default();
            known.said.words.let_in(user);
            known.said.heard = Some(By::new());
            if hosts {
                known.hosts.insert(user.clone());
            }
            known
        };
        let mut laptop = Book {
            invited_by: Some(eve.clone()),
            hosts: [eve.clone()].into(),
            ..Book::default()
        };
        laptop.words.let_in(&eve);
        // It says nothing of her to others.
        let mut said = laptop.clone();
        said.is_sure(None);
        assert!(!said.words.has(&eve) && said.hosts.is_empty());
        // And the phone knows better.
        laptop.compare_hosts(&mut known(&ann, true), &own, true);
        assert!(!laptop.words.has(&eve) && laptop.hosts.is_empty());

        let mut phone = Book::default();
        phone.words.let_in(&ann);
        let mut hears = known(&eve, true);
        phone.compare_hosts(&mut hears, &own, false);
        assert!(!hears.said.words.has(&eve) && hears.hosts.is_empty());
        // A group that it has never heard of.
        let mut hears = known(&eve, true);
        Book::default().compare_hosts(&mut hears, &own, false);
        assert!(hears.said.words.has(&eve) && hears.hosts.contains(&eve));
    }

    /// The laptop got its new version later, and the server had put Eve into the group by then.
    /// Whoever has an old tablet of this user names somebody for a group who only comes weeks later.
    #[test]
    fn whom_a_removed_device_named_doesnt_come_in_later() {
        let person = |name: &str| UserId::parse(format!("@{name}:x")).unwrap();
        let [ann, eve, zoe] = ["ann", "eve", "zoe"].map(person);
        let now = 1_800_000_000_000;
        let words = Words {
            inside: [&ann, &eve, &zoe].map(|one| (one.clone(), 1)).into(),
            ..Words::default()
        };
        let known = || Known {
            said: Said {
                words: words.clone(),
                heard: Some(By::new()),
                ..Said::default()
            },
            hosts: BTreeSet::from([eve.clone()]),
            ..Known::default()
        };
        let only_ann = BTreeSet::from([ann.clone()]);
        let all = BTreeSet::from([ann.clone(), eve.clone(), zoe.clone()]);
        let is_out = |by: &str| by == "TABLET itskey";
        let mut book = Book::default();
        book.hear(known(), false, now, now, "TABLET itskey");
        book.mine.insert(zoe.clone());
        // Ann is there when it comes.
        book.forget_whom_nobody_saw(&only_ann, true, |_| false);
        assert_eq!(book.on_trust.keys().collect::<Vec<_>>(), [&eve]);
        // Nobody passes the other one on until she's there.
        let mut said = book.clone();
        said.is_sure(Some(&only_ann));
        assert!(!said.words.has(&eve) && said.words.has(&ann) && said.words.has(&zoe));

        // The user has let her in on that device, and she comes days later.
        let mut later = book.clone();
        later.forget_whom_nobody_saw(&all, true, |_| false);
        assert!(later.words.has(&eve) && later.on_trust.is_empty());
        // The device is removed, and the server brings her in before this one looks.
        for there in [&all, &only_ann] {
            let mut book = book.clone();
            book.forget_whom_nobody_saw(there, true, is_out);
            assert!(!book.words.has(&eve) && !book.by_themselves(&eve));
            assert!(book.words.has(&ann) && book.words.has(&zoe));
        }

        // A new phone hears it all from the old one, which is removed before the list of a large group is here.
        let mut new = Book::default();
        new.hear(known(), true, now, now, "TABLET itskey");
        new.forget_whom_nobody_saw(&only_ann, false, is_out);
        assert!(new.words.has(&eve) && new.words.has(&zoe));
        new.forget_whom_nobody_saw(&all, true, is_out);
        assert!(new.words.has(&eve) && new.on_trust.is_empty());
    }

    #[test]
    fn a_list_from_before_is_news_only_for_a_new_device() {
        let (ann, eve) = (user_id!("@ann:x").to_owned(), user_id!("@eve:x").to_owned());
        let now = 1_000_000_000;
        let mut laptop = Book::default();
        for user in [&ann, &eve] {
            laptop.words.let_in(user);
            laptop.old.insert(user.clone());
        }
        let known = || Known {
            said: Said {
                words: laptop.words.clone(),
                heard: Some(super::By::new()),
                ..Said::default()
            },
            old: laptop.old.clone(),
            ..Known::default()
        };
        let mut phone = Book::default();
        phone.words.let_in(&ann);
        phone.old.insert(ann.clone());
        phone.hear(known(), false, now, now, "");
        assert!(phone.words.has(&ann) && !phone.words.has(&eve));
        let noted = phone.words.clone();
        assert!(!laptop.for_own_devices(Some(&noted)).has(&eve));
        assert!(laptop.for_own_devices(None).has(&eve));

        let mut new = Book::default();
        new.hear(known(), true, now, now, "");
        assert!(new.words.has(&ann) && new.words.has(&eve));
        assert!(new.only_there(&eve));
    }

    #[test]
    fn nobody_is_passed_on_whom_nobody_has_seen() {
        let (ann, ben, made_up) = (user_id!("@ann:x"), user_id!("@ben:x"), user_id!("@no:x"));
        let mut said = Said::default();
        said.words.let_in(ben);
        let mut honest = said.clone();
        let seen = [ann, ben].map(ToOwned::to_owned).into();
        assert!(!honest.only_about(&seen));
        assert_eq!(honest, said);

        let mut full = said.clone();
        full.words.let_in(made_up);
        full.words.put_out(made_up);
        full.who.insert(made_up.to_owned(), "f".to_owned());
        assert!(full.only_about(&seen));
        assert_eq!(full, said);
    }

    mod order {
        use crate::dice::Dice;
        use matrix_sdk::ruma::{OwnedUserId, UserId};

        use super::super::{
            BTreeMap, BTreeSet, Book, By, Known, MOST, Named, Out, Refused, Said, Who, Words,
            counts_more,
        };

        const CASES: usize = 3_000;

        fn person(name: &str) -> OwnedUserId {
            UserId::parse(format!("@{name}:x")).unwrap()
        }

        /// What somebody can have signed about these people. Each was let in for the first time at 10, went at 15, was let in
        /// again at 20 and so on. Nobody knows all of it.
        fn word(dice: &mut Dice, people: &[OwnedUserId]) -> Words {
            let mut words = Words::default();
            for user in people {
                if dice.roll(3) == 0 {
                    continue;
                }
                let often = 1 + dice.roll(4);
                words.inside.insert(user.clone(), often);
                words.at.insert(user.clone(), often * 10);
                let went = dice.roll(often + 1);
                if went > 0 {
                    words.outside.insert(user.clone(), went);
                    if dice.roll(3) > 0 {
                        words.gone.insert(user.clone(), went * 10 + 5);
                    }
                }
            }
            words
        }

        /// Everybody who has heard the same words knows the same, also if somebody else put some of them together.
        #[test]
        fn who_belongs_there_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0001);
            let people = ["ann", "ben", "eve"].map(person);
            for case in 0..CASES {
                let some = 2 + dice.roll(4);
                let all: Vec<_> = (0..some).map(|_| word(&mut dice, &people)).collect();
                let hears = |order: Vec<Words>| {
                    let mut known = Words::default();
                    order.iter().for_each(|one| known.take_in(one));
                    known
                };
                let first = hears(dice.shuffled(&all));
                assert_eq!(first, hears(dice.shuffled(&all)), "{case}: {all:?}");
                let (some, rest) = all.split_at(dice.roll(some + 1) as usize);
                let [some, rest] = [some, rest].map(|part| hears(part.to_vec()));
                assert_eq!(
                    first,
                    hears(vec![some.clone(), rest.clone()]),
                    "{case}: {all:?}"
                );
                assert_eq!(first, hears(vec![rest, some]), "{case}: {all:?}");
            }
        }

        /// With no more people who say it than are kept.
        #[test]
        fn by_whose_word_somebody_is_there_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0002);
            let people = ["eve", "mia", "zoe"].map(person);
            let signers = ["ann", "ben", "carl"].map(person);
            for case in 0..CASES {
                let mut all = Vec::new();
                for signer in &signers {
                    for _ in 0..dice.roll(3) {
                        let words = word(&mut dice, &people);
                        let by = Who::from([(signer.clone(), format!("{signer} key"))]);
                        let inside = words.inside.keys();
                        let by: By = inside.map(|user| (user.clone(), by.clone())).collect();
                        all.push((words, by));
                    }
                }
                if all.is_empty() {
                    continue;
                }
                let mut hears = || {
                    let mut book = Book::default();
                    for (words, by) in dice.shuffled(&all) {
                        book.take_in(&words, &by);
                    }
                    // By whose word somebody was there who is out says nothing any more.
                    let Book { words, through, .. } = book;
                    let through = through.into_iter().filter(|(user, _)| words.has(user));
                    let through: By = through.collect();
                    (words, through)
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        /// As in `learn_from`: some of those who name the group may do it for all, and others only invited this user.
        #[test]
        fn what_the_group_is_called_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0003);
            for case in 0..CASES {
                let some = 2 + dice.roll(4);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let name = dice.one_of(&["Crew", "Garden", "Boat"]).to_owned();
                        let at = 1 + dice.roll(4);
                        (Named { name, at }, dice.roll(2) == 0)
                    })
                    .collect();
                let mut hears = || {
                    let mut book = Book::default();
                    for (named, may) in dice.shuffled(&all) {
                        let known = book.named.as_ref().map(Named::order);
                        if counts_more(known, book.named_unsure, named.order(), may) {
                            book.named = Some(named);
                            book.named_unsure = !may;
                        }
                    }
                    (book.named, book.named_unsure)
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        /// What one of this user's devices says to the others, with parts of it once more.
        #[test]
        fn what_own_devices_say_of_a_group_hangs_on_no_order() {
            const NOW: u64 = 1_000;
            let mut dice = Dice(0x51ce_0004);
            let people = ["ann", "ben", "eve"].map(person);
            for case in 0..CASES {
                let some = 2 + dice.roll(4);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let named = (dice.roll(2) == 0).then(|| Named {
                            name: dice.one_of(&["Crew", "Garden"]).to_owned(),
                            at: 1 + dice.roll(4),
                        });
                        let said = Said {
                            words: word(&mut dice, &people),
                            named,
                            heard: Some(By::new()),
                            ..Said::default()
                        };
                        let hosts: BTreeSet<_> =
                            (0..dice.roll(2)).map(|_| dice.one_of(&people)).collect();
                        (dice.one_of(&["PHONE key", "TABLET key"]), said, hosts)
                    })
                    .collect();
                let mut hears = || {
                    let mut book = Book::default();
                    for (by, said, hosts) in dice.shuffled(&all) {
                        let known = Known {
                            said,
                            hosts,
                            ..Known::default()
                        };
                        book.hear(known, false, NOW, NOW, by);
                    }
                    (book.words, book.hosts, book.named)
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        /// More than are kept, and some of them went at the same moment.
        #[test]
        fn whom_this_user_took_out_last_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0005);
            for case in 0..CASES / 3 {
                let all: Vec<_> = (0..40)
                    .map(|_| Out {
                        user: person(&format!("somebody{}", dice.roll(30))),
                        at: 1 + dice.roll(8),
                        often: None,
                        still: None,
                    })
                    .collect();
                let mut hears = || {
                    let mut book = Book::default();
                    for out in dice.shuffled(&all) {
                        book.say_out_too(out);
                    }
                    book.out_here
                };
                assert_eq!(hears(), hears(), "{case}");
            }
        }

        /// All of these have a number.
        #[test]
        fn as_whom_somebody_knows_the_others_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0006);
            let people = ["eve", "mia"].map(person);
            for case in 0..CASES {
                let some = 2 + dice.roll(3);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let mut who = Who::new();
                        for user in &people {
                            if dice.roll(3) > 0 {
                                who.insert(user.clone(), dice.one_of(&["one", "two"]).to_owned());
                            }
                        }
                        (who, 1 + dice.roll(3), format!("{:08x}", dice.roll(1 << 32)))
                    })
                    .collect();
                let mut hears = || {
                    let mut book = Book::default();
                    for (who, number, name) in dice.shuffled(&all) {
                        book.knows_as("@ann:x", who, "her key".to_owned(), number, name);
                    }
                    (book.who, book.who_from)
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        #[test]
        fn which_names_were_refused_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0007);
            for case in 0..CASES {
                let all: Vec<_> = (0..6)
                    .map(|_| Refused {
                        named: (0..dice.roll(4)).map(|_| dice.roll(30)).collect(),
                        pictured: (0..dice.roll(4)).map(|_| dice.roll(30)).collect(),
                    })
                    .collect();
                let mut hears = || {
                    let mut known = Refused::default();
                    for one in dice.shuffled(&all) {
                        known.add(one);
                    }
                    known
                };
                assert_eq!(hears(), hears(), "{case}");
            }
        }

        /// The same as `learn_from` does with somebody's word that this person is out. One who `may` say so is an admin, and
        /// the other one only invited this user.
        fn says_out(book: &mut Book, user: &OwnedUserId, often: u64, may: bool) {
            let before = book.words.outside.get(user).copied().unwrap_or(0);
            let words = Words {
                outside: BTreeMap::from([(user.clone(), often)]),
                ..Words::default()
            };
            book.take_in(&words, &By::new());
            if may {
                book.is_sure_if(user, |words| words.out_after(user, often));
            } else {
                book.is_unsure(user, before);
            }
        }

        /// What this user signs of it then.
        fn passes_on(book: &Book) -> Words {
            let mut said = book.clone();
            said.is_sure(None);
            said.words
        }

        /// Mallory, who invited this user and may take out nobody, says that Eve went a trillion times. An admin took her out
        /// once. Nobody could let her in again with a number that counts.
        #[test]
        fn a_number_of_one_who_may_not_say_it_isnt_passed_on() {
            let eve = person("eve");
            let hears = |order: [(u64, bool); 2]| {
                let mut book = Book::default();
                book.words.inside.insert(eve.clone(), 1);
                for (often, may) in order {
                    says_out(&mut book, &eve, often, may);
                }
                assert!(!book.words.has(&eve));
                passes_on(&book).outside[&eve]
            };
            let (mallorys, admins) = ((MOST, false), (1, true));
            assert_eq!(hears([admins, mallorys]), 1);
            assert_eq!(hears([mallorys, admins]), 1);
        }

        #[test]
        fn what_is_passed_on_of_those_who_are_out_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0008);
            let eve = person("eve");
            for case in 0..CASES {
                let often = 1 + dice.roll(4);
                let some = 2 + dice.roll(3);
                let all: Vec<_> = (0..some)
                    .map(|_| (1 + dice.roll(5), dice.roll(2) == 0))
                    .collect();
                let mut hears = || {
                    let mut book = Book::default();
                    book.words.inside.insert(eve.clone(), often);
                    for (often, may) in dice.shuffled(&all) {
                        says_out(&mut book, &eve, often, may);
                    }
                    (book.words.clone(), passes_on(&book))
                };
                assert_eq!(hears(), hears(), "{case}: {often} {all:?}");
            }
        }

        /// The user let Eve in, and she went. Ben let her in again. Carl, an admin, only knows that she went.
        #[test]
        fn who_is_back_by_the_word_of_others_isnt_there_by_the_word_of_this_user() {
            let [ben, carl, eve] = ["ben", "carl", "eve"].map(person);
            let by = |who: &OwnedUserId| {
                By::from([(
                    eve.clone(),
                    Who::from([(who.clone(), format!("{who} key"))]),
                )])
            };
            let word = |often: u64, at: u64, gone: Option<u64>| Words {
                inside: BTreeMap::from([(eve.clone(), often)]),
                outside: BTreeMap::from([(eve.clone(), 1)]),
                at: BTreeMap::from([(eve.clone(), at)]),
                gone: gone.map(|at| (eve.clone(), at)).into_iter().collect(),
            };
            let bens = (word(2, 20, None), by(&ben));
            let carls = (word(1, 10, Some(15)), by(&carl));
            let hears = |order: [&(Words, By); 2]| {
                let mut book = Book::default();
                book.words.inside.insert(eve.clone(), 1);
                book.words.at.insert(eve.clone(), 10);
                book.mine.insert(eve.clone());
                for (words, by) in order {
                    book.take_in(words, by);
                }
                assert!(book.words.has(&eve));
                // It turns out that this Ben was somebody else.
                let mut later = book.clone();
                later.read.insert(ben.to_string(), "words".to_owned());
                later.unlearn(&BTreeSet::from([ben.clone()]), |_, _| false);
                let only_heard = book.only_heard();
                (book.mine, only_heard, later.words.has(&eve))
            };
            assert_eq!(hears([&carls, &bens]), hears([&bens, &carls]));
        }

        /// The phone took Max out, and tells the laptop in two messages: how often he came and went, and what each message
        /// in the group has to say. The server swaps them.
        #[test]
        fn who_was_taken_out_is_said_whichever_part_comes_first() {
            let max = person("max");
            let now = super::super::right_now();
            let mut before = Book::default();
            before.words.inside.insert(max.clone(), 1);
            before.words.at.insert(max.clone(), now - 60_000);
            let mut words = before.words.clone();
            words.put_out(&max);
            let out = Out {
                user: max.clone(),
                at: now - 1_000,
                often: Some(1),
                still: None,
            };
            let hears = |order: [bool; 2]| {
                let mut laptop = before.clone();
                for is_out in order {
                    let mut known = Known::default();
                    if is_out {
                        known.out = vec![out.clone()];
                    } else {
                        known.said.words = words.clone();
                        known.said.heard = Some(By::new());
                    }
                    laptop.hear(known, false, now, now, "PHONE key");
                }
                assert!(!laptop.words.has(&max));
                laptop.out_to_say(now)
            };
            assert_eq!(hears([false, true]), [out.clone()]);
            assert_eq!(hears([true, false]), [out.clone()]);
        }

        /// Two words of an app from before, which gave them no number. Which one is newer nobody knows.
        #[test]
        fn two_words_without_a_number_count_the_same_in_any_order() {
            let eve = person("eve");
            let knows_her = Who::from([(eve.clone(), "her key".to_owned())]);
            let all = [(knows_her, "b"), (Who::new(), "c")];
            let hears = |order: [usize; 2]| {
                let mut book = Book::default();
                book.words.inside.insert(eve.clone(), 1);
                for one in order {
                    let (who, name) = all[one].clone();
                    book.knows_as("@ann:x", who, "key".to_owned(), 0, name.to_owned());
                }
                book.who
            };
            assert_eq!(hears([0, 1]), hears([1, 0]));
        }
    }
}
