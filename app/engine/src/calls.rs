//! Calls: who is in one, ringing, and the keys that encrypt sound and picture.
//!
//! Media goes through LiveKit, which can't decrypt it. Every device in a call
//! has a random 32-byte key of its own for what it sends, and gives it to the
//! other devices in the call in Olm version 3 messages. When someone joins or
//! leaves, every device makes a new key: a newcomer can't open what was
//! recorded before, and someone who left can't open what comes after.
//!
//! The server sees who is in a call and when, but no key.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use matrix_sdk::{
    Room, RoomState,
    encryption::{Encryption, identities::Device},
    reqwest::StatusCode,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId,
        UInt, UserId,
        api::client::{
            delayed_events::update_delayed_event::UpdateAction, state::get_state_event_for_key,
        },
        events::{
            AnySyncStateEvent, AnyToDeviceEvent, AnyToDeviceEventContent, Mentions, StateEventType,
            room::member::MembershipState,
            rtc::notification::{CallIntent, NotificationType, RtcNotificationEventContent},
        },
        serde::Raw,
    },
};
use matrix_sdk_base::{
    crypto::CollectStrategy,
    deserialized_responses::{
        EncryptionInfo, RawAnySyncOrStrippedState, VerificationLevel, VerificationState,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, Notify, oneshot},
    task::AbortHandle,
};
use url::Url;

use crate::{
    Active, Engine, Error, Result,
    clock::{in_calls as now, in_calls_at_least as there_at_least, in_calls_here as here},
    done, parse,
    rooms::CALL_MEMBER,
    vault::{Secret, random_secret},
};

const KEY_EVENT: &str = "io.github.orion2809.call.key";
const ASK_EVENT: &str = "io.github.orion2809.call.key.ask";
const RING_EVENT: &str = "io.github.orion2809.call.ring";
const DECLINE_EVENT: &str = "io.github.orion2809.call.decline";
/// LiveKit keeps this many keys per person, so that a switch isn't audible.
const KEY_SLOTS: u8 = 16;
/// How long the others get to receive a new key before it's used.
const SWITCH_AFTER: Duration = Duration::from_millis(1500);
/// Whether they have it or not: the server passes it on, and it could take as long as it likes, while
/// somebody who left goes on hearing what is sent with the old one.
const SWITCH_BY: Duration = Duration::from_secs(5);
/// No longer than this for sending a key, or asking the server for devices that the app doesn't know.
const KEY_TAKES: Duration = Duration::from_secs(20);
const LOOK_TAKES: Duration = Duration::from_secs(3);
/// A device that asks for a key again and again gets it this often at most.
const ANSWER_EVERY: Duration = Duration::from_secs(1);
/// How often a device can say that it's there for a new visit. Everybody gets a new key each time.
const NEW_VISIT_EVERY: Duration = Duration::from_secs(5);
/// The server is asked for a device that the app doesn't know this often at most.
const LOOK_EVERY: Duration = Duration::from_secs(10);
/// The server takes a device out of the call when it wasn't heard for this long.
const GONE_AFTER: Duration = Duration::from_secs(30);
/// How long a call goes on with the same key while the chat can't be reached and only the call can. Whoever runs the
/// network could make it so, and somebody who was removed would go on listening.
const CUT_OFF: Duration = Duration::from_secs(5 * 60);

fn cut_off() -> Duration {
    // So that a test doesn't take five minutes.
    #[cfg(debug_assertions)]
    if let Ok(short) = std::env::var("NACRE_CUT_OFF") {
        return Duration::from_millis(short.parse().unwrap_or(1000));
    }
    CUT_OFF
}
/// A call that is over must not hold up the next one.
const LEAVE_WITHIN: Duration = Duration::from_secs(5);
/// Whoever answers finds the call within this time, or it's over.
const ANSWERS_WITHIN: Duration = Duration::from_secs(4);
const RING_FOR: Duration = Duration::from_secs(45);
/// The ring can arrive before the chat says that there is a call.
const RING_WAITS: Duration = Duration::from_secs(20);
/// Meanwhile the server is asked for it, and what it says holds until the chat says more.
const RING_ASKS_EVERY: Duration = Duration::from_secs(2);
const HOLDS_FOR: Duration = Duration::from_secs(2 * 60);
/// Nothing that another device says about a call keeps the next word waiting for longer.
const MESSAGE_TAKES: Duration = Duration::from_secs(45);
/// So many calls of one person ring within a minute.
const RINGS_A_MINUTE: usize = 5;
const NO_CHAT: &str = "the chat isn’t known";
const NOT_HERE: &str = "this person isn’t in the chat";
const NOT_THEY: &str = "its sender isn’t in the chat";
/// This can be otherwise a moment later.
const TOO_EARLY: [&str; 3] = [NO_CHAT, NOT_HERE, NOT_THEY];

/// This person declined that call, or gave it up.
fn note_over(
    over: &std::sync::Mutex<VecDeque<(OwnedEventId, OwnedUserId)>>,
    event: OwnedEventId,
    by: &UserId,
    own: Option<&UserId>,
) {
    let mut over = over.lock().expect("not poisoned");
    // Nobody pushes out what the others said.
    let theirs = |(_, user): &(OwnedEventId, OwnedUserId)| user == by;
    if over.iter().filter(|one| theirs(one)).count() >= OVER_EACH
        && let Some(oldest) = over.iter().position(theirs)
    {
        over.remove(oldest);
    }
    if over.len() == MOST_OVER {
        // What the user said on another device stays longest, or it would ring here again.
        let others = over.iter().position(|(_, user)| Some(&**user) != own);
        over.remove(others.unwrap_or(0));
    }
    over.push_back((event, by.to_owned()));
}

/// Whether both the user and whoever sent this are in the chat that it names. If not everyone there is known, the server
/// is asked once.
async fn is_in_the_chat_of(
    client: &matrix_sdk::Client,
    raw: &Raw<AnyToDeviceEvent>,
    sender: &UserId,
    asked: &mut bool,
) -> bool {
    let content = raw.get_field::<Value>("content").ok().flatten();
    let room = content.and_then(|content| RoomId::parse(content["room"].as_str()?).ok());
    let room = room.and_then(|room| client.get_room(&room));
    let Some(room) = room.filter(|room| room.state() == RoomState::Joined) else {
        return false;
    };
    if !*asked && !room.are_members_synced() {
        *asked = true;
        let _ = crate::error::soon(room.sync_members()).await;
    }
    let member = room.get_member_no_sync(sender).await.ok().flatten();
    member.is_some_and(|member| *member.membership() == MembershipState::Join)
}
/// Keys too. In a large group where people come and go all the time it's one every few seconds.
const WORDS_A_MINUTE: usize = 200;
const MINUTE: Duration = Duration::from_secs(60);
/// Calls that start within this many milliseconds become one.
const SAME_MOMENT: u64 = 10_000;
/// Nobody goes by what a device said longer ago than this. It's gone without the server having noticed.
const STALE_AFTER: u64 = 4 * 60 * 60 * 1000;

fn stale_after() -> u64 {
    // So that a test doesn't take four hours.
    #[cfg(debug_assertions)]
    if let Some(short) = std::env::var("NACRE_CALL_STALE")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return short;
    }
    STALE_AFTER
}

/// What someone goes into who doesn't start a call.
struct Answers {
    /// Of the ring.
    call: Option<String>,
    /// Who rang. They can have changed for another call since, if two began at the same moment.
    from: Option<OwnedUserId>,
    /// Without this, a new call begins if nobody is there.
    only: bool,
}

impl Answers {
    /// Whoever answers a ring goes to whoever rang, whatever else the server shows there. Everybody else
    /// goes to the oldest one.
    fn lead_to(&self, all: &[InCall]) -> Option<String> {
        let named = |one: &&InCall| self.call.as_ref() == Some(&one.call);
        let caller = |one: &&InCall| self.from.as_ref() == Some(&one.member.user);
        let first = || all.first().filter(|_| self.from.is_none());
        let there = all.iter().find(named).or_else(|| all.iter().find(caller));
        there.or_else(first).map(|one| one.call.clone())
    }
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub(crate) struct Member {
    pub user: OwnedUserId,
    pub device: OwnedDeviceId,
}

impl Member {
    /// The name of this device in the LiveKit room.
    fn identity(&self) -> String {
        format!("{}|{}", self.user, self.device)
    }
}

/// When the chat doesn't list this device any more, it goes back in at once, but not again and again.
const SEEN_TO_BE_OUT: Duration = Duration::from_secs(5);

/// Joining and leaving, one at a time. Who hangs up while the call is still being made isn't put
/// into it a moment later.
#[derive(Default)]
pub(crate) struct Joining {
    turn: Mutex<()>,
    /// Goes up with every wish to leave.
    left: AtomicU64,
    /// Whoever still makes a call hears at once that nobody wants it any more.
    given_up: Notify,
    /// The server's goodbye for the last call. It stays in place for a moment, because a message
    /// from a bad connection can still arrive and put this device back into the call.
    goodbye: std::sync::Mutex<Vec<(OwnedRoomId, String)>>,
}

/// When each person asked for something lately that covers the screen.
#[derive(Default)]
pub(crate) struct Lately(std::sync::Mutex<BTreeMap<OwnedUserId, Vec<Instant>>>);

impl Lately {
    /// Whether they may once more: `most` times `within` this long.
    pub(crate) fn may(&self, user: &UserId, now: Instant, most: usize, within: Duration) -> bool {
        let mut all = self.0.lock().expect("not poisoned");
        let lately = all.entry(user.to_owned()).or_default();
        lately.retain(|at| now - *at < within);
        if lately.len() >= most {
            return false;
        }
        lately.push(now);
        true
    }
}

/// The call this device is in.
pub(crate) struct OpenCall {
    room: Room,
    call: String,
    /// Made anew each time this device joins. Only a key that was sent for it counts: the server can hold
    /// back a message with a key and pass it on much later, and then an old call would play as this one.
    visit: String,
    me: Member,
    /// The newest key that each of the others sent, by when it was made. One from before that has no say
    /// any more, whoever still has it.
    newest: std::sync::Mutex<BTreeMap<Member, u64>>,
    /// The earliest time that the server gave for someone in this call.
    started: AtomicU64,
    /// Only one ring at a time.
    ringing: Mutex<()>,
    state: Mutex<Keys>,
    /// Which key this device sends with, by when it was made.
    used: AtomicU64,
    tasks: std::sync::Mutex<Vec<AbortHandle>>,
    /// Devices that the app doesn't know, and when it last asked the server for them.
    looked_for: std::sync::Mutex<BTreeMap<Member, Instant>>,
    /// The goodbye that the server says for this device when it goes silent.
    goodbye: Arc<std::sync::Mutex<Option<String>>>,
    /// The ringing that this device started, until someone else was in the call.
    rings: Mutex<Option<OwnedEventId>>,
    /// To look at once who is still in it.
    look: Arc<Notify>,
    /// To see at once whether the server still has this device in it.
    back: Arc<Notify>,
    /// The chat can't be reached for so long that nobody knows who is still in it. Until it says so, nobody is
    /// given a key.
    is_cut_off: AtomicBool,
    /// This device sends with a key that nobody has, since it was cut off.
    is_unheard: AtomicBool,
    /// The chat has said that this device is in the call, and since when it was last seen to be missing there.
    was_listed: AtomicBool,
    missed_at: std::sync::Mutex<Option<Instant>>,
    /// How many looks in a row were over before everybody had been looked at.
    late: std::sync::atomic::AtomicU32,
}

/// Which visit each device in the call is there for, as the chat says. The server could write something
/// else there. Then the key doesn't count for that device, and it asks for it.
type Visits = BTreeMap<Member, Option<String>>;

#[derive(Clone)]
struct OwnKey {
    index: u8,
    key: Secret,
    /// Goes up with every key.
    made: u64,
}

struct Keys {
    now: OwnKey,
    /// Nobody was given it yet.
    is_unused: bool,
    /// It couldn't be sent. Those whom it was for may have it all the same.
    missed: bool,
    /// The devices that have the current key, and which visit of theirs it was for.
    shared_with: Visits,
    /// Who asked for the key again, and when.
    asked: BTreeMap<Member, Instant>,
    /// Those who said themselves that they're here for another visit than the one that stands in the chat:
    /// that one, and theirs. The server can keep it back that somebody left and came again.
    came_again: BTreeMap<Member, (Option<String>, String)>,
}

impl Keys {
    fn new(index: u8) -> Self {
        /// Over all calls.
        static LAST: AtomicU64 = AtomicU64::new(0);
        // By the clock here alone, one that was ahead and is right again after a restart would make a key that
        // everybody takes for an older one.
        let now = crate::clock::there_for_sure().unwrap_or_else(crate::disappearing::now);
        let last = LAST.try_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
            Some(now.max(last + 1))
        });
        Self {
            now: OwnKey {
                index,
                key: random_secret(),
                made: now.max(last.unwrap_or_default() + 1),
            },
            is_unused: true,
            missed: false,
            shared_with: Visits::new(),
            asked: BTreeMap::new(),
            came_again: BTreeMap::new(),
        }
    }

    /// These are given the newest one. Devices that it doesn't reach count as served: they ask when they
    /// need it.
    fn is_given_to(&mut self, visits: Visits) -> OwnKey {
        self.is_unused = false;
        self.shared_with = visits;
        self.now.clone()
    }

    /// Another key, that nobody has.
    fn renew(&mut self) {
        let asked = std::mem::take(&mut self.asked);
        let came_again = std::mem::take(&mut self.came_again);
        *self = Keys::new((self.now.index + 1) % KEY_SLOTS);
        (self.asked, self.came_again) = (asked, came_again);
    }
}

impl OpenCall {
    /// The newest one, for a connection that is only now being made.
    async fn own_key(&self) -> OwnKey {
        let own = self.state.lock().await.now.clone();
        self.used.fetch_max(own.made, Ordering::SeqCst);
        own
    }

    /// Whether this is the newest key of that device, or once more the same.
    fn is_newest(&self, member: &Member, made: u64) -> bool {
        let mut all = self.newest.lock().expect("not poisoned");
        let newest = all.entry(member.clone()).or_default();
        let is_newest = *newest <= made;
        *newest = made.max(*newest);
        is_newest
    }

    fn may_look_for(&self, member: &Member) -> bool {
        let mut looked = self.looked_for.lock().expect("not poisoned");
        let now = Instant::now();
        if looked
            .get(member)
            .is_some_and(|last| now - *last < LOOK_EVERY)
        {
            return false;
        }
        looked.insert(member.clone(), now);
        true
    }
}

impl Drop for OpenCall {
    fn drop(&mut self) {
        for task in self.tasks.get_mut().expect("not poisoned") {
            task.abort();
        }
    }
}

/// Who in a chat isn't who they seem to be.
struct Wrong {
    /// Strangers and intruders. Nobody knows when it's missing.
    here: Option<BTreeSet<OwnedUserId>>,
    /// Whom others know as somebody else, if it was asked for everybody.
    otherwise: Option<BTreeSet<OwnedUserId>>,
    /// About whom that was asked.
    asked: BTreeSet<OwnedUserId>,
}

#[derive(Serialize, Deserialize)]
struct KeyMessage {
    room: OwnedRoomId,
    call: String,
    index: u8,
    key: String,
    made: u64,
    /// Those that it's for.
    visits: Vec<String>,
}

/// "Your key didn't reach me." Messages can get lost, and without the key
/// nobody would hear the sender until someone joins or leaves.
#[derive(Serialize, Deserialize)]
struct KeyAsk {
    room: OwnedRoomId,
    call: String,
    visit: String,
}

/// Sent to every device of everyone in the chat. The chat itself also gets a
/// note about the call, but that can arrive before its room key.
#[derive(Serialize, Deserialize)]
struct Ring {
    room: OwnedRoomId,
    call: String,
    event: OwnedEventId,
    video: bool,
    until: u64,
}

#[derive(Serialize, Deserialize)]
struct Declined {
    room: OwnedRoomId,
    event: OwnedEventId,
}

#[derive(Deserialize)]
struct Ticket {
    url: String,
    token: String,
}

impl Ticket {
    /// Whether this is what we asked for: encrypted on the way, in this
    /// device's name, and for this call. With another name the media server
    /// could show one person as someone else.
    fn fits(&self, server: &Url, identity: &str, name: &str) -> bool {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let Ok(url) = Url::parse(&self.url) else {
            return false;
        };
        // Without TLS only for a chat server on this computer, which has none either.
        let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "10.0.2.2"));
        let safe = match url.scheme() {
            "wss" => true,
            "ws" => here && server.scheme() == "http",
            _ => false,
        };
        let claims = self.token.split('.').nth(1);
        let claims = claims.and_then(|claims| URL_SAFE_NO_PAD.decode(claims).ok());
        let claims = claims.and_then(|claims| serde_json::from_slice::<Value>(&claims).ok());
        safe && claims
            .is_some_and(|claims| claims["sub"] == *identity && claims["video"]["room"] == *name)
    }
}

#[derive(Deserialize)]
struct RoomArg {
    room: OwnedRoomId,
}

async fn say_declined(room: &Room, ring: &matrix_sdk::ruma::EventId) -> Result<()> {
    let content = room
        .make_decline_call_event(ring)
        .await
        .map_err(|error| Error::new("internal", error.to_string()))?;
    let send = || room.send(content.clone()).into_future();
    crate::error::soon(Box::pin(crate::error::until_it_settles(send))).await?;
    Ok(())
}

/// Something couldn't be read. It's looked at again at once, and not with the next news.
fn look_soon(open: &OpenCall) {
    let look = open.look.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        look.notify_one();
    });
    keep(open, task.abort_handle());
}

impl Engine {
    pub(crate) async fn calls_command(&self, command: &str, args: Value) -> Result<Option<Value>> {
        let active = self.active().await?;
        Ok(match command {
            // Starts a call, or joins the one that is on.
            "calls.join" => {
                #[derive(Deserialize)]
                struct Join {
                    room: OwnedRoomId,
                    #[serde(default)]
                    video: bool,
                    /// Of a ring that is answered, or the one that everyone goes to.
                    call: Option<String>,
                    from: Option<OwnedUserId>,
                    /// Not for someone who answers: if nobody is there any more, nobody is called.
                    #[serde(default = "yes")]
                    rings: bool,
                }
                let join: Join = parse(args)?;
                let answers = Answers {
                    call: join.call,
                    from: join.from,
                    only: !join.rings,
                };
                Some(Box::pin(self.join_call(&active, &join.room, join.video, answers)).await?)
            }
            // The chat said that a call goes on, but nobody is there.
            "calls.ring" => {
                #[derive(Deserialize)]
                struct RingAgain {
                    #[serde(default)]
                    video: bool,
                }
                let RingAgain { video } = parse(args)?;
                let open = active.call.lock().await.clone();
                let open = open.ok_or_else(|| Error::not_found("call"))?;
                // Whoever hangs up, and somebody who comes in, doesn't wait for this.
                let _turn = open.ringing.lock().await;
                let before = open.rings.lock().await.clone();
                let event = match before {
                    Some(event) => event,
                    None => {
                        let ring = self.ring(&active, &open.room, &open.call, video);
                        let event = Box::pin(ring).await?;
                        *open.rings.lock().await = Some(event.clone());
                        let now = active.call.lock().await.clone();
                        // They hung up meanwhile. The others stop ringing.
                        if now.is_none_or(|now| !Arc::ptr_eq(&now, &open))
                            && let Some(event) = open.rings.lock().await.take()
                        {
                            let room = open.room.room_id().to_owned();
                            let message = Declined { room, event };
                            let tell =
                                self.tell_devices(&active, &open.room, DECLINE_EVENT, &message);
                            let _ = tokio::time::timeout(LEAVE_WITHIN, Box::pin(tell)).await;
                        }
                        event
                    }
                };
                Some(json!({ "ring": event }))
            }
            // A new ticket for the call that this device is in, for when the
            // media connection broke. For everyone else nothing changes.
            "calls.ticket" => {
                let open = active.call.lock().await.clone();
                let open = open.ok_or_else(|| Error::not_found("call"))?;
                // After a long break the server has taken this device out, and nobody gives it a key.
                open.back.notify_one();
                let ticket =
                    Box::pin(self.ticket(&active, &open.room, &open.call, &open.me)).await?;
                let own = open.own_key().await;
                Some(json!({
                    "call": open.call,
                    "url": ticket.url,
                    "token": ticket.token,
                    "identity": open.me.identity(),
                    "index": own.index,
                    "key": STANDARD.encode(*own.key),
                    "made": own.made,
                }))
            }
            // Something arrives from this device that no key here opens.
            "calls.ask_key" => {
                #[derive(Deserialize)]
                struct Ask {
                    identity: String,
                }
                let Ask { identity } = parse(args)?;
                let open = active.call.lock().await.clone();
                let open = open.ok_or_else(|| Error::not_found("call"))?;
                let all = everyone_in_calls(&open.room).await?;
                let members = of_call(&all, &open.call);
                let member = members.into_iter().find(|one| one.identity() == identity);
                let member = member.ok_or_else(|| Error::not_found("device"))?;
                self.ask_key(&active, &open, member).await;
                done()
            }
            "calls.leave" => {
                Box::pin(self.leave_call(&active)).await?;
                done()
            }
            "calls.members" => {
                let RoomArg { room } = parse(args)?;
                let open = active.call.lock().await.clone();
                let (call, all) = match open.filter(|open| open.room.room_id() == room) {
                    // The one this device is in, whatever else starts beside it.
                    Some(open) => (
                        Some(open.call.clone()),
                        everyone_in_calls(&open.room).await?,
                    ),
                    // If two calls start at the same moment, everyone picks the older one.
                    None => {
                        let all = everyone_in_calls(&self.room(&active, &room)?).await?;
                        (all.first().map(|one| one.call.clone()), all)
                    }
                };
                let members = all.iter().filter(|one| Some(&one.call) == call.as_ref());
                let members = members.map(|one| {
                    json!({
                        "user": one.member.user,
                        "device": one.member.device,
                        "since": one.since,
                        // The clock of the interface can be another one.
                        "ago": now().saturating_sub(one.since),
                    })
                });
                let me = active.client.device_id();
                let mut others = all.iter().filter(|one| {
                    Some(&*one.member.user) != active.client.user_id()
                        || Some(&*one.member.device) != me
                });
                // Where somebody who joins now would come to.
                let running = others.clone().next().map(|one| one.call.clone());
                let there = others
                    .clone()
                    .filter(|one| Some(&one.call) == running.as_ref());
                let there: BTreeSet<_> = there.map(|one| one.member.user.clone()).collect();
                let here = others
                    .by_ref()
                    .filter(|one| Some(&one.call) == call.as_ref());
                Some(json!({
                    "call": call, "running": running, "there": there, "others": here.count(),
                    "members": members.collect::<Vec<_>>(),
                }))
            }
            "calls.decline" => {
                #[derive(Deserialize)]
                struct Decline {
                    room: OwnedRoomId,
                    event: OwnedEventId,
                }
                let Decline { room, event } = parse(args)?;
                let room = self.room(&active, &room)?;
                // Another device of this person answered a moment ago. The call goes on there.
                let answered = everyone_in_calls(&room).await.is_ok_and(|all| {
                    let own = room.own_user_id();
                    // They went in after the one who calls. One that lost its line in the call before can still be
                    // listed there, and that is why the other one calls back.
                    all.iter().filter(|one| one.member.user == own).any(|mine| {
                        let before =
                            |one: &&InCall| one.call == mine.call && one.since < mine.since;
                        all.iter()
                            .filter(|one| one.member.user != own)
                            .any(|one| before(&one))
                    })
                });
                if answered {
                    return Ok(done());
                }
                // The user's other devices stop ringing as well. First, because
                // the chat's own note about the call may not be here, or not
                // open yet.
                let message = Declined {
                    room: room.room_id().to_owned(),
                    event,
                };
                Box::pin(self.tell_devices(&active, &room, DECLINE_EVENT, &message)).await;
                if let Err(error) = say_declined(&room, &message.event).await {
                    tracing::warn!("The chat doesn't say that the call was declined: {error}");
                    if error.is_for_now() {
                        active.spawn(self.clone().decline_later(
                            Arc::downgrade(&active),
                            room,
                            message,
                        ));
                    }
                }
                done()
            }
            _ => None,
        })
    }

    /// Somebody declined without a connection. Their other devices would go on ringing, and the chat would say on
    /// all of them that the call was missed.
    async fn decline_later(self, account: std::sync::Weak<Active>, room: Room, message: Declined) {
        let began = Instant::now();
        for wait in [3, 4, 5, 6, 8, 10, 12, 30, 60, 300, 900] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let Some(active) = account.upgrade() else {
                return;
            };
            if let Err(error) = say_declined(&room, &message.event).await {
                if error.is_for_now() {
                    continue;
                }
                return tracing::warn!("The chat never says that a call was declined: {error}");
            }
            // By then it rings nowhere any more.
            if began.elapsed() < Duration::from_secs(50) {
                self.tell_devices(&active, &room, DECLINE_EVENT, &message)
                    .await;
            }
            return;
        }
    }

    async fn join_call(
        &self,
        active: &Arc<Active>,
        room_id: &OwnedRoomId,
        video: bool,
        answers: Answers,
    ) -> Result<Value> {
        let room = self.room(active, room_id)?;
        let left = active.joining.left.load(Ordering::SeqCst);
        let hung_up = || Error::new("left", "You hung up.");
        let still = || match active.joining.left.load(Ordering::SeqCst) == left {
            true => Ok(()),
            false => Err(hung_up()),
        };
        // Whoever hangs up, or calls somebody else, doesn't wait for a server that takes its time.
        let given_up = || async {
            loop {
                let told = active.joining.given_up.notified();
                if still().is_err() {
                    return;
                }
                told.await;
            }
        };
        let _turn = active.joining.turn.lock().await;
        tokio::select! {
            may = Box::pin(self.may_send(&room)) => may.map_err(as_of_a_call)?,
            () = given_up() => return Err(hung_up()),
        }
        Box::pin(self.leave_open_call(active)).await?;

        let me = Member {
            user: active.client.user_id().expect("signed in").to_owned(),
            device: active.client.device_id().expect("signed in").to_owned(),
        };
        // Whoever calls right after the app woke up can't know yet that they're being called, or that the others
        // are in a call already. Two calls beside each other don't find together later.
        // And whoever was taken out while the app was closed would get the key of the call.
        let knows = async {
            let wait = active.news.wait(&active.client);
            // Somebody waits at the other end.
            let limit = Duration::from_secs(if answers.only { 2 } else { 20 });
            if !tokio::time::timeout(limit, wait).await.unwrap_or(false) {
                let knows = active.news.ask_who_is_there(&room).await;
                if !knows && !active.news.are_here(&active.client).await {
                    return Err(Error::new("offline", "The server can’t be reached."));
                }
            }
            self.may_send(&room).await
        };
        tokio::select! {
            may = Box::pin(knows) => may.map_err(as_of_a_call)?,
            () = given_up() => return Err(hung_up()),
        }
        // Right after hanging up, this device may still be listed in the last call.
        let mut all = everyone_in_calls(&room).await?;
        all.retain(|one| one.member != me);
        // Word of who is in it can come a moment after the ring.
        let until = Instant::now() + ANSWERS_WITHIN;
        while answers.only && answers.lead_to(&all).is_none() {
            if Instant::now() > until {
                return Err(Error::new("call_over", "The call is over."));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            still()?;
            all = everyone_in_calls(&room).await?;
            all.retain(|one| one.member != me);
        }
        let running = answers.lead_to(&all);
        let others = running.as_deref().map(|call| of_call(&all, call));
        let starts = running.is_none();
        let call = running.unwrap_or_else(random_name);
        let ticket = tokio::select! {
            ticket = self.ticket(active, &room, &call, &me) => ticket?,
            () = given_up() => return Err(hung_up()),
        };

        let open = Arc::new(OpenCall {
            room: room.clone(),
            call: call.clone(),
            visit: random_name(),
            me: me.clone(),
            newest: Default::default(),
            started: AtomicU64::new(u64::MAX),
            ringing: Default::default(),
            state: Mutex::new(Keys::new(0)),
            used: Default::default(),
            tasks: Default::default(),
            looked_for: Default::default(),
            goodbye: Default::default(),
            rings: Default::default(),
            look: Default::default(),
            back: Default::default(),
            is_cut_off: Default::default(),
            is_unheard: Default::default(),
            was_listed: Default::default(),
            missed_at: Default::default(),
            late: Default::default(),
        });
        still()?;
        *active.call.lock().await = Some(open.clone());
        let goes_in = async {
            Box::pin(self.stay_in_call(active, &open)).await?;
            // Everyone who is in already gets this device's key right away.
            let others = others.into_iter().flatten().collect();
            let others = Box::pin(self.approved(active, &open, others)).await;
            let visits = visits(&all, &call, &others);
            let own = open.state.lock().await.is_given_to(visits.clone());
            Box::pin(self.share_key(active, &open, &own, others, visits)).await;
            Ok::<_, Error>(())
        };
        // Whoever hangs up says goodbye right after this.
        tokio::select! {
            went = goes_in => went?,
            () = given_up() => return Err(hung_up()),
        }
        self.watch_call(active, &open);

        let ring = match starts {
            true => {
                still()?;
                let rings = async {
                    let ring = Box::pin(self.start_ringing(&room, &call, video)).await?;
                    // From here on hanging up can take it back.
                    *open.rings.lock().await = Some(ring.event.clone());
                    Box::pin(self.tell_of_ring(active, &room, &ring)).await;
                    Ok::<_, Error>(ring.event)
                };
                tokio::select! {
                    ring = rings => Some(ring?),
                    () = given_up() => return Err(hung_up()),
                }
            }
            false => None,
        };
        let own = open.own_key().await;
        Ok(json!({
            "call": call,
            "url": ticket.url,
            "token": ticket.token,
            "identity": me.identity(),
            "index": own.index,
            "key": STANDARD.encode(*own.key),
            "made": own.made,
            "started": starts,
            "ring": ring,
        }))
    }

    pub(crate) async fn leave_call(&self, active: &Active) -> Result<()> {
        active.joining.left.fetch_add(1, Ordering::SeqCst);
        active.joining.given_up.notify_waiters();
        let _turn = active.joining.turn.lock().await;
        self.leave_open_call(active).await
    }

    /// The user blocked somebody, here or on another device. A call with them, for two, ends.
    pub(crate) async fn look_whether_blocked(active: &Active) {
        if let Some(open) = active.call.lock().await.as_ref() {
            open.look.notify_one();
        }
    }

    async fn is_with_somebody_blocked(&self, active: &Active, open: &OpenCall) -> bool {
        let Ok(blocked) = crate::blocked::people(&active.client).await else {
            // It's asked again with the next look, and that one comes soon.
            look_soon(open);
            return false;
        };
        if blocked.is_empty() {
            return false;
        }
        let other = crate::rooms::other_person(&open.room).await;
        other.is_some_and(|other| blocked.contains(&other))
    }

    async fn leave_open_call(&self, active: &Active) -> Result<()> {
        let Some(open) = active.call.lock().await.take() else {
            return Ok(());
        };
        for task in open.tasks.lock().expect("not poisoned").drain(..) {
            task.abort();
        }
        let goodbye = open.goodbye.lock().expect("not poisoned").take();
        if let Some(goodbye) = goodbye {
            let mut all = active.joining.goodbye.lock().expect("not poisoned");
            all.retain(|(room, _)| room != open.room.room_id());
            all.push((open.room.room_id().to_owned(), goodbye));
        }
        self.emit(
            "calls.left",
            json!({ "room": open.room.room_id(), "call": open.call }),
        );
        // Nobody answered yet. Their devices stop ringing.
        if let Some(event) = open.rings.lock().await.take() {
            let room = open.room.room_id().to_owned();
            let message = Declined { room, event };
            let tell = self.tell_devices(active, &open.room, DECLINE_EVENT, &message);
            let _ = tokio::time::timeout(LEAVE_WITHIN, tell).await;
        }
        // Someone who was removed from the chat can't say goodbye there.
        if open.room.state() != RoomState::Joined {
            return Ok(());
        }
        let key = state_key(&open.me);
        let leave = open.room.send_state_event_raw(CALL_MEMBER, &key, json!({}));
        // On a bad connection the server's goodbye does it a little later.
        match tokio::time::timeout(LEAVE_WITHIN, leave.into_future()).await {
            Ok(left) => left.map(drop).map_err(Into::into),
            Err(_) => Ok(()),
        }
    }

    /// The server's goodbye for the last call would take this device out of the next one in that
    /// chat as well. The goodbyes in other chats stay: on a bad connection they may be the only
    /// word that this device left there.
    async fn take_back_goodbye(&self, active: &Active, room: &RoomId) {
        let goodbye = {
            let mut all = active.joining.goodbye.lock().expect("not poisoned");
            let at = all.iter().position(|(there, _)| there == room);
            at.map(|at| all.swap_remove(at).1)
        };
        let Some(goodbye) = goodbye else { return };
        let cancelled = active
            .client
            .update_delayed_event(goodbye, UpdateAction::Cancel, None);
        if let Err(error) = cancelled.await {
            // It may have been said already.
            tracing::debug!("The server's own goodbye wasn't taken back: {error}");
        }
    }

    /// Say in the chat that this device is in the call, and make the server
    /// take that back when it doesn't hear from the device any more.
    async fn stay_in_call(&self, active: &Arc<Active>, open: &Arc<OpenCall>) -> Result<()> {
        let key = state_key(&open.me);
        let content = membership(open);
        // Without a goodbye, a device that is lost now would stay in the call for hours. Only a server
        // that really doesn't know them gets by without: others can refuse once, for example when the
        // sign-in ran out at this very moment.
        let mut tries = 0;
        let goodbye = loop {
            let goodbye = open
                .room
                .send_state_event_raw(CALL_MEMBER, &key, json!({}))
                .into_delayed(GONE_AFTER)
                .await;
            let error = match goodbye {
                Ok(goodbye) => break Some(goodbye.delay_id),
                Err(error) => error,
            };
            tracing::warn!("The server didn't take the goodbye for a call: {error:?}");
            if unknown_to_the_server(&error) {
                break None;
            }
            tries += 1;
            let error = Error::from(error);
            if error.code == "offline" || tries == 3 {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        };
        open.goodbye
            .lock()
            .expect("not poisoned")
            .clone_from(&goodbye);
        // Not any earlier: until now joining could fail, and then the old one may be the only word
        // that this device isn't in the last call any more.
        self.take_back_goodbye(active, open.room.room_id()).await;
        open.room
            .send_state_event_raw(CALL_MEMBER, &key, content)
            .await?;

        let mut delay_id = goodbye;
        let client = active.client.clone();
        let kept = open.goodbye.clone();
        let note = move |id: &str| *kept.lock().expect("not poisoned") = Some(id.to_owned());
        let (room, me) = (open.room.clone(), open.me.clone());
        let (call, back) = (Arc::downgrade(open), open.back.clone());
        let mut said = Instant::now();
        let engine = self.clone();
        // Once the chat has said what happened meanwhile. It comes over another connection, and can take longer.
        let active_client = active.client.clone();
        let is_back = move |open: &Arc<OpenCall>| {
            if !open.is_cut_off.load(Ordering::SeqCst) {
                return;
            }
            let (client, now) = (active_client.clone(), Instant::now());
            let again = Arc::downgrade(open);
            let task = tokio::spawn(async move {
                client.heard_after(Some(now)).await;
                if let Some(open) = again.upgrade() {
                    open.is_cut_off.store(false, Ordering::SeqCst);
                    open.look.notify_one();
                }
            });
            keep(open, task.abort_handle());
        };
        let mut reached = Instant::now();
        let task = tokio::spawn(async move {
            loop {
                let _ = tokio::time::timeout(GONE_AFTER / 3, back.notified()).await;
                let refreshed = match &delay_id {
                    Some(id) => {
                        let id = id.clone();
                        let restart = client.update_delayed_event(id, UpdateAction::Restart, None);
                        restart.await.is_ok()
                    }
                    None => true,
                };
                let Some(open) = call.upgrade() else { return };
                let key = state_key(&me);
                if refreshed {
                    // Without a goodbye nobody can tell here.
                    reached = Instant::now();
                    is_back(&open);
                    // An older goodbye, made on a bad connection, can have taken us out. Or someone
                    // wrote over our entry, which those who come later would go by. And in a long call
                    // it gets too old for the others, who then send this device no key any more.
                    let old = said.elapsed() > Duration::from_millis(stale_after() / 2);
                    if old || !stands_there(&open).await {
                        let content = membership(&open);
                        let again = room.send_state_event_raw(CALL_MEMBER, &key, content);
                        if again.await.is_ok() {
                            said = Instant::now();
                        }
                    }
                    continue;
                }
                // Out of reach for too long: the server took us out. Go back in.
                let again = room
                    .send_state_event_raw(CALL_MEMBER, &key, json!({}))
                    .into_delayed(GONE_AFTER);
                if let Ok(again) = again.await {
                    note(&again.delay_id);
                    // The server can still have the one before, and would take this device out with it.
                    let before = delay_id.replace(again.delay_id);
                    let content = membership(&open);
                    let entry = room.send_state_event_raw(CALL_MEMBER, &key, content);
                    let taken_back = async {
                        if let Some(before) = before {
                            let action = UpdateAction::Cancel;
                            let _ = client.update_delayed_event(before, action, None).await;
                        }
                    };
                    let _ = tokio::join!(taken_back, entry.into_future());
                    reached = Instant::now();
                    is_back(&open);
                } else if reached.elapsed() > cut_off()
                    && !open.is_cut_off.swap(true, Ordering::SeqCst)
                {
                    // Somebody can have been taken out of the chat meanwhile. Those who stay get another one once
                    // the chat can be reached.
                    let mut state = open.state.lock().await;
                    state.renew();
                    state.missed = true;
                    open.is_unheard.store(true, Ordering::SeqCst);
                    engine.switch_later(&open, state.now.clone(), Duration::ZERO);
                    drop(state);
                    engine.emit("calls.cut_off", json!({ "call": open.call }));
                }
            }
        });
        open.tasks
            .lock()
            .expect("not poisoned")
            .push(task.abort_handle());
        Ok(())
    }

    /// Get a ticket for the call from the ticket service. It asks the chat
    /// server who we are, and learns nothing about the chat.
    async fn ticket(
        &self,
        active: &Active,
        room: &Room,
        call: &str,
        me: &Member,
    ) -> Result<Ticket> {
        let unavailable = || no_ticket(StatusCode::NOT_FOUND);
        let server = active.client.homeserver();
        let service = server.join("/_nacre/call/ticket");
        let service = service.map_err(|_| unavailable())?.to_string();
        // Tests run the service at another address. An app that people get has no such switch.
        #[cfg(debug_assertions)]
        let service = std::env::var("NACRE_CALL_SERVICE").unwrap_or(service);
        let proof = active.client.account().request_openid_token().await?;
        let ask = json!({
            "proof": { "access_token": proof.access_token, "server": proof.matrix_server_name },
            "device": me.device,
            "call": call_name(room, call),
        });
        let answer = crate::http::client()
            .post(service)
            .header("content-type", "application/json")
            .body(ask.to_string())
            .timeout(Duration::from_secs(10))
            .send()
            .await
            // The chat server just answered, so this is most likely the connection.
            .map_err(|_| Error::new("offline", "The server can’t be reached."))?;
        if !answer.status().is_success() {
            tracing::warn!("The call service answered {}", answer.status());
            return Err(no_ticket(answer.status()));
        }
        let answer = answer.bytes().await.map_err(|_| unavailable())?;
        let ticket: Ticket = serde_json::from_slice(&answer).map_err(|_| unavailable())?;
        if !ticket.fits(&server, &me.identity(), &call_name(room, call)) {
            tracing::warn!("The call service gave a ticket for something else");
            return Err(unavailable());
        }
        Ok(ticket)
    }

    /// Follow who is in the call, and change keys when that changes.
    fn watch_call(&self, active: &Arc<Active>, open: &Arc<OpenCall>) {
        let engine = self.clone();
        let (active, call) = (Arc::downgrade(active), Arc::downgrade(open));
        let room = open.room.clone();
        let task = tokio::spawn(async move {
            // Someone leaves the call, is removed from the chat, or loses their device.
            let calls = room.subscribe_to_state_events(StateEventType::from(CALL_MEMBER));
            let people = room.subscribe_to_state_events(StateEventType::RoomMember);
            // What the server tells of a removal isn't among the changes of a chat that one is in.
            let mut now = room.subscribe_info();
            let gone = async move {
                while now.get().state() == RoomState::Joined && now.next().await.is_some() {}
            };
            let mut changes = Signals::default();
            changes.follow(calls);
            changes.follow(people);
            changes.follow(futures_util::stream::once(gone));
            if let Ok(devices) = room.client().encryption().devices_stream().await {
                changes.follow(devices);
            }
            let look = match call.upgrade() {
                Some(open) => open.look.clone(),
                None => return,
            };
            loop {
                {
                    let (Some(active), Some(open)) = (active.upgrade(), call.upgrade()) else {
                        return;
                    };
                    engine.follow_members(&active, &open).await;
                }
                // The timeout catches memberships that ran out by themselves.
                tokio::select! {
                    _ = tokio::time::timeout(Duration::from_secs(20), changes.next()) => (),
                    () = look.notified() => (),
                }
            }
        });
        open.tasks
            .lock()
            .expect("not poisoned")
            .push(task.abort_handle());
    }

    async fn follow_members(&self, active: &Arc<Active>, open: &Arc<OpenCall>) {
        if open.room.state() != RoomState::Joined {
            // Not from this task, which ends with the call.
            let (engine, active) = (self.clone(), active.clone());
            self.emit("calls.removed", json!({ "room": open.room.room_id() }));
            tokio::spawn(async move { engine.leave_call(&active).await });
            return;
        }
        if self.is_with_somebody_blocked(active, open).await {
            let (engine, active) = (self.clone(), active.clone());
            tokio::spawn(async move { engine.leave_call(&active).await });
            return;
        }
        let Ok(all) = everyone_in_calls(&open.room).await else {
            // Whoever was taken out hears on until there's a new key.
            look_soon(open);
            return;
        };
        // The server can have said a goodbye that this device made on a bad line, and took it out with that. The
        // others don't hear it any more then.
        let is_listed = all
            .iter()
            .any(|one| one.member == open.me && one.call == open.call);
        if is_listed {
            open.was_listed.store(true, Ordering::SeqCst);
        } else if open.was_listed.load(Ordering::SeqCst) {
            let mut missed_at = open.missed_at.lock().expect("not poisoned");
            if missed_at.is_none_or(|at| at.elapsed() > SEEN_TO_BE_OUT) {
                *missed_at = Some(Instant::now());
                open.back.notify_one();
            }
        }
        // Kept, because the one who started it may leave first.
        let started = all.iter().find(|one| one.call == open.call);
        let started = started.map_or(u64::MAX, |one| one.since);
        let started = started.min(open.started.fetch_min(started, Ordering::Relaxed));
        let call = right_call(&all, &open.call, started);
        let members = of_call(&all, call);
        let others: BTreeSet<_> = members
            .iter()
            .filter(|member| **member != open.me)
            .cloned()
            .collect();
        // Whoever isn't there any more has the key that this device sends with. That changes before the
        // server is asked for anything: it could keep the answer back.
        {
            let mut state = open.state.lock().await;
            if state.shared_with.keys().any(|one| !others.contains(one)) {
                state.renew();
                self.switch_later(open, state.now.clone(), SWITCH_BY);
            }
        }
        let mut shown = Vec::new();
        // What the server is asked for here can take as long as it likes. Nothing of somebody whose keys it
        // doesn't show can be opened anyway.
        let mut changed = BTreeMap::new();
        let there = self
            .known_here(&active.client, members.iter().map(|one| &one.user))
            .await;
        let wrong = self.wrong_ones(&open.room, Some(&there)).await;
        let until = tokio::time::Instant::now() + LOOK_TAKES;
        for member in &members {
            if !changed.contains_key(&member.user) {
                let is_changed = self.is_changed_among(&open.room, &wrong, &member.user);
                let is_changed = match tokio::time::timeout_at(until, is_changed).await {
                    Ok(is_changed) => is_changed,
                    // Another member can have used up the time. What is known here needs no answer.
                    Err(_) => {
                        member.user != open.room.own_user_id()
                            && self
                                .identity_changed(&active.client, &member.user)
                                .await
                                .unwrap_or(true)
                    }
                };
                changed.insert(member.user.clone(), is_changed);
            }
            shown.push(json!({
                "user": member.user, "device": member.device, "identity": member.identity(),
                // Otherwise nothing more is played with a key of theirs.
                "fine": !changed[&member.user],
            }));
        }
        self.emit(
            "calls.members",
            json!({ "room": open.room.room_id(), "call": call, "members": shown }),
        );

        if !others.is_empty() {
            open.rings.lock().await.take();
        }
        let is_alone = others.is_empty();
        // A device that was removed, or whose owner's identity changed, counts as gone.
        let others = self.approved(active, open, others).await;
        let is_heard = is_alone || !others.is_empty();
        // Whoever left and came back within a moment is here for another visit.
        let mut visits = visits(&all, call, &others);
        {
            let mut state = open.state.lock().await;
            // Until the chat says something newer.
            state
                .came_again
                .retain(|member, (stands, _)| visits.get(member) == Some(stands));
            for (member, (_, said)) in &state.came_again {
                visits.insert(member.clone(), Some(said.clone()));
            }
            if visits == state.shared_with && !state.missed {
                return;
            }
        }
        if open.is_cut_off.load(Ordering::SeqCst) {
            return;
        }
        // Someone came or went: a new key for all that are there now.
        let own = {
            let mut state = open.state.lock().await;
            // Nobody was given this one. But what was said with it, while nobody was there, could be played to
            // whoever comes now.
            if !state.is_unused || open.used.load(Ordering::SeqCst) >= state.now.made {
                state.renew();
            }
            state.is_given_to(visits.clone())
        };
        self.switch_later(open, own.clone(), SWITCH_BY);
        // Beside this, because the next one can leave while the server still takes its time.
        let (engine, active, call) = (self.clone(), active.clone(), open.clone());
        let task = tokio::spawn(async move {
            engine.share_key(&active, &call, &own, others, visits).await;
            let is_sent = {
                let state = call.state.lock().await;
                state.now.made == own.made && !state.missed
            };
            engine.switch_later(&call, own, SWITCH_AFTER);
            if is_heard && is_sent {
                tokio::time::sleep(SWITCH_AFTER).await;
            }
            if is_heard
                && is_sent
                && !call.is_cut_off.load(Ordering::SeqCst)
                && call.is_unheard.swap(false, Ordering::SeqCst)
            {
                let over = json!({ "call": call.call, "over": true });
                engine.emit("calls.cut_off", over);
            }
        });
        keep(open, task.abort_handle());
    }

    /// Send with this key after a while, unless there's a newer one by then.
    fn switch_later(&self, open: &Arc<OpenCall>, own: OwnKey, after: Duration) {
        let (engine, open_again) = (self.clone(), Arc::downgrade(open));
        let task = tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let Some(open) = open_again.upgrade() else {
                return;
            };
            if open.used.fetch_max(own.made, Ordering::SeqCst) < own.made {
                let key = STANDARD.encode(*own.key);
                engine.emit_key(
                    &open.room,
                    &open.call,
                    &open.me,
                    own.index,
                    &key,
                    Some(own.made),
                );
            }
        });
        keep(open, task.abort_handle());
    }

    /// This device has removed someone from a chat. If they're in the call with it, everyone who stays
    /// gets a new key right away, and not when the server tells of the removal.
    pub(crate) async fn call_goes_on_without(&self, active: &Active, room: &Room) {
        let open = active.call.lock().await.clone();
        if open.is_some_and(|open| open.room.room_id() == room.room_id()) {
            // What this device knows itself doesn't wait for the server.
            self.look_at_call(active, room).await;
            if let Err(error) = room.sync_members().await {
                tracing::warn!("Couldn't ask who is left in the chat: {error}");
            }
            self.look_at_call(active, room).await;
        }
    }

    /// Somebody may have to go from a call in this chat, or can stay in it now.
    pub(crate) async fn look_at_call(&self, active: &Active, room: &Room) {
        let open = active.call.lock().await.clone();
        if let Some(open) = open.filter(|open| open.room.room_id() == room.room_id()) {
            open.look.notify_one();
        }
    }

    /// With when it was made, if it's this device's own.
    fn emit_key(
        &self,
        room: &Room,
        call: &str,
        member: &Member,
        index: u8,
        key: &str,
        made: Option<u64>,
    ) {
        self.emit(
            "calls.key",
            json!({
                "room": room.room_id(),
                "call": call,
                "identity": member.identity(),
                "index": index,
                "key": key,
                "made": made,
            }),
        );
    }

    /// Whether this person's identity changed and wasn't accepted yet, or others in the chat know
    /// them as somebody else, or nobody there let them in.
    async fn is_changed(&self, room: &Room, user: &UserId) -> bool {
        if user == room.own_user_id() {
            return false;
        }
        let wrong = self.wrong_ones(room, None).await;
        self.is_changed_among(room, &wrong, user).await
    }

    /// What [`Self::is_changed`] has to know of the whole chat.
    async fn wrong_ones(&self, room: &Room, everybody: Option<&[OwnedUserId]>) -> Wrong {
        let here = async {
            let mut all = crate::let_in::strangers_in_time(room).await?;
            // In a chat for two, only the server can have put somebody else there.
            all.extend(crate::rooms::intruders(room).await?);
            Ok::<_, Error>(all.into_iter().collect())
        };
        let otherwise = match everybody {
            Some(all) => crate::let_in::known_otherwise(room, all.to_vec())
                .await
                .ok(),
            None => None,
        };
        Wrong {
            here: here.await.ok(),
            otherwise: otherwise.map(|all| all.into_iter().collect()),
            asked: everybody.unwrap_or_default().iter().cloned().collect(),
        }
    }

    /// Those whose identity is known on this device. About anybody else the server is asked, and the others don't
    /// wait for that.
    async fn known_here<'a>(
        &self,
        client: &matrix_sdk::Client,
        users: impl Iterator<Item = &'a OwnedUserId>,
    ) -> Vec<OwnedUserId> {
        let encryption = client.encryption();
        let mut known = Vec::new();
        for user in users.collect::<BTreeSet<_>>() {
            if matches!(encryption.get_user_identity(user).await, Ok(Some(_))) {
                known.push(user.clone());
            }
        }
        known
    }

    async fn is_changed_among(&self, room: &Room, wrong: &Wrong, user: &UserId) -> bool {
        if user == room.own_user_id() {
            return false;
        }
        if wrong.here.as_ref().is_none_or(|all| all.contains(user)) {
            return true;
        }
        let otherwise = match &wrong.otherwise {
            Some(all) if wrong.asked.contains(user) => all.contains(user),
            // Not asked for everybody, or it failed for one of them.
            _ => {
                let otherwise = crate::let_in::known_otherwise(room, vec![user.to_owned()]).await;
                otherwise.map_or(true, |all| !all.is_empty())
            }
        };
        otherwise
            || self
                .identity_changed(&room.client(), user)
                .await
                .unwrap_or(true)
    }

    /// Those of these devices that may have a call key: their owner approved
    /// them, and the owner is still who they were.
    async fn approved(
        &self,
        active: &Active,
        open: &OpenCall,
        members: BTreeSet<Member>,
    ) -> BTreeMap<Member, Device> {
        let encryption = active.client.encryption();
        let known = async |member: &Member| {
            let device = encryption.get_device(&member.user, &member.device).await;
            device.ok().flatten()
        };
        let mut devices = BTreeMap::new();
        // Anybody can say of any number of devices that they're in the call.
        let mut asked = BTreeSet::new();
        // Those whom this device knows need nothing from the server, and don't wait for the others.
        let (mut here, mut new) = (Vec::new(), Vec::new());
        for member in members {
            match known(&member).await {
                Some(_) => here.push(member),
                None => new.push(member),
            }
        }
        let there = self
            .known_here(&active.client, here.iter().chain(&new).map(|one| &one.user))
            .await;
        // Once for all of them: each look reads what the whole group says about each other, and in a large one the
        // time would be over before everybody was looked at. They'd get no key, again and again.
        let wrong = self.wrong_ones(&open.room, Some(&there)).await;
        let until = tokio::time::Instant::now() + LOOK_TAKES;
        let mut is_late = false;
        for member in here.into_iter().chain(new) {
            // One changed identity must not keep the key from everyone else.
            let is_changed = self.is_changed_among(&open.room, &wrong, &member.user);
            let is_changed = tokio::time::timeout_at(until, is_changed).await;
            is_late |= is_changed.is_err();
            if is_changed.unwrap_or(true) {
                tracing::warn!("{} gets no key: their identity changed", member.identity());
                continue;
            }
            let mut device = known(&member).await;
            if device.is_none() && asked.insert(member.user.clone()) && open.may_look_for(&member) {
                // A device that is newer than our last look. The others don't wait long for it.
                let look = encryption.request_user_identity(&member.user);
                let _ = tokio::time::timeout_at(until, look).await;
                device = known(&member).await;
                // The answer can have shown somebody else, who approved that device.
                let is_changed = self.is_changed_among(&open.room, &wrong, &member.user);
                let is_changed = tokio::time::timeout_at(until, is_changed).await;
                is_late |= is_changed.is_err();
                if is_changed.unwrap_or(true) {
                    device = None;
                }
            }
            // So can the news that come by themselves, between that look and the device.
            if member.user != open.room.own_user_id()
                && self
                    .identity_changed(&active.client, &member.user)
                    .await
                    .unwrap_or(true)
            {
                device = None;
            }
            match device {
                Some(device)
                    if device.is_cross_signed_by_owner()
                        && !device.is_blacklisted()
                        && !is_unclear(&active.client, &device).await =>
                {
                    devices.insert(member, device);
                }
                _ => tracing::warn!(
                    "{} isn't an approved device, so it gets no key",
                    member.identity()
                ),
            }
        }
        // Whoever was only left out because the time was over doesn't wait for the next look at everybody.
        if is_late {
            let times = open.late.fetch_add(1, Ordering::SeqCst).min(4);
            let look = open.look.clone();
            let task = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1 << times)).await;
                look.notify_one();
            });
            keep(open, task.abort_handle());
        } else {
            open.late.store(0, Ordering::SeqCst);
        }
        devices
    }

    /// Give the current key to these devices, in Olm version 3 messages.
    async fn send_key(
        &self,
        active: &Active,
        open: &OpenCall,
        own: &OwnKey,
        devices: &BTreeMap<Member, Device>,
        visits: Vec<String>,
    ) -> Result<()> {
        if devices.is_empty() {
            return Ok(());
        }
        let message = KeyMessage {
            room: open.room.room_id().to_owned(),
            call: open.call.clone(),
            index: own.index,
            key: STANDARD.encode(*own.key),
            made: own.made,
            visits,
        };
        let content: Raw<AnyToDeviceEventContent> =
            Raw::new(&message).expect("valid JSON").cast_unchecked();
        let encryption = active.client.encryption();
        let send = encryption.encrypt_and_send_raw_to_device(
            devices.values().collect(),
            KEY_EVENT,
            content,
            CollectStrategy::IdentityBasedStrategy,
        );
        let slow = |_| Error::new("offline", "The server took too long.");
        let failed = tokio::time::timeout(KEY_TAKES, send)
            .await
            .map_err(slow)??;
        if !failed.is_empty() {
            // They ask for it when they need it.
            tracing::warn!("{} devices didn't get the call key", failed.len());
        }
        Ok(())
    }

    async fn share_key(
        &self,
        active: &Active,
        open: &OpenCall,
        own: &OwnKey,
        with: BTreeMap<Member, Device>,
        visits: Visits,
    ) {
        let for_visits = visits.values().flatten().cloned().collect();
        // Nothing else waits for the server meanwhile.
        if let Err(error) = self.send_key(active, open, own, &with, for_visits).await {
            tracing::warn!("The call key wasn't sent: {error:?}");
            // Try again on the next look.
            let mut state = open.state.lock().await;
            state.missed |= state.now.made == own.made;
        }
    }

    /// Ask a device in the call for the key that it uses now.
    async fn ask_key(&self, active: &Active, open: &OpenCall, member: Member) {
        let devices = self.approved(active, open, [member].into()).await;
        if devices.is_empty() {
            return;
        }
        let ask = KeyAsk {
            room: open.room.room_id().to_owned(),
            call: open.call.clone(),
            visit: open.visit.clone(),
        };
        let content: Raw<AnyToDeviceEventContent> =
            Raw::new(&ask).expect("valid JSON").cast_unchecked();
        let strategy = CollectStrategy::IdentityBasedStrategy;
        let sent = active
            .client
            .encryption()
            .encrypt_and_send_raw_to_device(
                devices.values().collect(),
                ASK_EVENT,
                content,
                strategy,
            )
            .await;
        tracing::warn!(
            "A call key didn't arrive, asked for it again: {}",
            sent.is_ok()
        );
    }

    /// Only a device that the current key was meant for gets it again.
    async fn answer_ask(&self, active: &Active, ask: KeyAsk, sender: Member) {
        let Some(open) = active.call.lock().await.clone() else {
            return;
        };
        if open.call != ask.call || open.room.room_id() != ask.room {
            return;
        }
        let mut state = open.state.lock().await;
        let Some(visit) = state.shared_with.get(&sender).cloned() else {
            return;
        };
        let is_new = visit.as_ref() != Some(&ask.visit);
        let every = if is_new {
            NEW_VISIT_EVERY
        } else {
            ANSWER_EVERY
        };
        if state
            .asked
            .get(&sender)
            .is_some_and(|at| at.elapsed() < every)
        {
            return;
        }
        state.asked.insert(sender.clone(), Instant::now());
        if is_new {
            // They left, and what was said before that was closed with this key. The media server could play
            // it to them as if it was said now. So there's a new one for everybody.
            let stands = state.came_again.get(&sender).map(|(stands, _)| stands);
            let stands = stands.unwrap_or(&visit).clone();
            state.came_again.insert(sender, (stands, ask.visit));
            open.look.notify_one();
            return;
        }
        let own = state.now.clone();
        drop(state);
        let devices = self.approved(active, &open, [sender].into()).await;
        let sent = self
            .send_key(active, &open, &own, &devices, vec![ask.visit])
            .await;
        if let Err(error) = sent {
            tracing::warn!("The call key wasn't sent again: {error:?}");
        }
    }

    async fn ring(
        &self,
        active: &Active,
        room: &Room,
        call: &str,
        video: bool,
    ) -> Result<OwnedEventId> {
        let ring = self.start_ringing(room, call, video).await?;
        self.tell_of_ring(active, room, &ring).await;
        Ok(ring.event)
    }

    async fn tell_of_ring(&self, active: &Active, room: &Room, ring: &Ring) {
        let missed = self.tell_devices(active, room, RING_EVENT, ring).await;
        let (engine, event) = (self.clone(), ring.event.clone());
        active.spawn(async move {
            // The chat shows that somebody called. But nothing rings there now.
            if missed.await.unwrap_or(false) {
                engine.emit("calls.rings_nowhere", json!({ "ring": event }));
            }
        });
    }

    async fn start_ringing(&self, room: &Room, call: &str, video: bool) -> Result<Ring> {
        // The others compare it with the server's clock too.
        let now = MilliSecondsSinceUnixEpoch(UInt::new_saturating(now()));
        let mut content = RtcNotificationEventContent::new(now, RING_FOR, NotificationType::Ring);
        content.call_intent = Some(if video {
            CallIntent::Video
        } else {
            CallIntent::Audio
        });
        content.mentions = Some(Mentions::with_room_mention());
        let send = || room.send(content.clone()).into_future();
        let sent = crate::error::until_it_settles(send).await?;
        let event = sent.response.event_id;
        let until = u64::from(now.get()) + RING_FOR.as_millis() as u64;
        Ok(Ring {
            room: room.room_id().to_owned(),
            call: call.to_owned(),
            event,
            video,
            until,
        })
    }

    /// Send something to all other approved devices of the people in a chat,
    /// the user's own included.
    ///
    /// The answer comes once it isn't tried any more: whether it reached no device of anybody else.
    async fn tell_devices(
        &self,
        active: &Active,
        room: &Room,
        kind: &str,
        message: &impl Serialize,
    ) -> oneshot::Receiver<bool> {
        let (say, missed) = oneshot::channel();
        let encryption = active.client.encryption();
        let mut devices: Vec<Device> = Vec::new();
        // Somebody may have been removed a moment ago.
        let _ = room.sync_members().await;
        let everybody = crate::rooms::who_is_here(room).await.unwrap_or_default();
        // Once for all of them: in a large group each of these reads the whole list.
        let wrong = self.wrong_ones(room, Some(&everybody)).await;
        for user in everybody {
            if self.is_changed_among(room, &wrong, &user).await {
                tracing::warn!("{kind} doesn't go to someone whose identity changed");
                continue;
            }
            let all = match encryption.get_user_devices(&user).await {
                Ok(all) => all,
                Err(error) => {
                    tracing::warn!(
                        "{kind} doesn't go to someone, their devices can't be read: {error}"
                    );
                    continue;
                }
            };
            for device in all.devices() {
                if device.is_cross_signed_by_owner()
                    && !device.is_blacklisted()
                    && Some(device.device_id()) != active.client.device_id()
                    && !is_unclear(&active.client, &device).await
                {
                    devices.push(device);
                }
            }
        }
        if devices.is_empty() {
            tracing::warn!("{kind} has no device to go to");
            let _ = say.send(true);
            return missed;
        }
        let own = room.own_user_id().to_owned();
        let of_others =
            move |all: &[Device]| all.iter().filter(|device| device.user_id() != own).count();
        let asked = of_others(&devices);
        let content: Raw<AnyToDeviceEventContent> =
            Raw::new(message).expect("valid JSON").cast_unchecked();
        send_to(&encryption, kind, &content, &mut devices).await;
        if devices.is_empty() {
            let _ = say.send(asked == 0);
            return missed;
        }
        // Those that it didn't reach get it once more, without anyone waiting for that.
        let kind = kind.to_owned();
        active.spawn(async move {
            for pause in [1, 4] {
                tokio::time::sleep(Duration::from_secs(pause)).await;
                send_to(&encryption, &kind, &content, &mut devices).await;
                if devices.is_empty() {
                    break;
                }
            }
            let _ = say.send(of_others(&devices) == asked);
        });
        missed
    }

    /// Hang up wherever the chat says that this device is in a call and it isn't: the app was closed
    /// during a call, or a word from a bad connection came after everything that could take it back.
    /// Everyone else would see that call going on for hours.
    fn watch_forgotten_calls(&self, active: &Arc<Active>) {
        let mut changes = active.client.room_info_notable_update_receiver();
        let mut state = active.sync.state();
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            use tokio::sync::broadcast::error::{RecvError, TryRecvError};
            loop {
                // Nothing is said of all chats, or only of those that have news.
                let mut news = Some(BTreeSet::new());
                tokio::select! {
                    change = changes.recv() => match change {
                        Ok(change) => drop(news.as_mut().map(|all| all.insert(change.room_id))),
                        Err(RecvError::Lagged(_)) => news = None,
                        Err(RecvError::Closed) => return,
                    },
                    now = state.next() => match now {
                        Some(matrix_sdk_ui::sync_service::State::Running) => news = None,
                        Some(_) => continue,
                        None => return,
                    },
                }
                // The news of the last goodbye may be on its way.
                tokio::time::sleep(Duration::from_secs(2)).await;
                loop {
                    match changes.try_recv() {
                        Ok(change) => drop(news.as_mut().map(|all| all.insert(change.room_id))),
                        Err(TryRecvError::Lagged(_)) => news = None,
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                let Some(active) = weak.upgrade() else { return };
                leave_forgotten_calls(&active, news).await;
            }
        });
    }

    pub(crate) fn watch_calls(&self, active: &Arc<Active>) {
        self.watch_forgotten_calls(active);
        // Keys from the other devices in a call.
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        let mut messages = Box::pin(active.client.subscribe_to_custom_to_device_messages(vec![
            KEY_EVENT.into(),
            ASK_EVENT.into(),
            RING_EVENT.into(),
            DECLINE_EVENT.into(),
        ]));
        active.spawn(async move {
            while let Some(message) = messages.next().await {
                let Some(active) = weak.upgrade() else { return };
                let Some(info) = message.encryption_info else {
                    tracing::warn!("Ignored a call message that wasn't encrypted");
                    continue;
                };
                let kind = message.raw.get_field::<String>("type").ok().flatten();
                // Whatever holds one of them up, the next one can be a ring.
                let work = Box::pin(engine.receive(&active, kind.as_deref(), &message.raw, &info));
                let done =
                    tokio::time::timeout(MESSAGE_TAKES, crate::long("a word on a call", work));
                let Err(reason) = done.await.unwrap_or(Err("it took too long")) else {
                    continue;
                };
                // The news of the chat come over another connection, and can be behind the ring.
                let is_early = TOO_EARLY.contains(&reason);
                if is_early
                    && kind.as_deref() == Some(DECLINE_EVENT)
                    && let Ok(Some(declined)) = message.raw.get_field::<Declined>("content")
                {
                    let own = active.client.user_id();
                    note_over(&EARLY_OVER, declined.event, &info.sender, own);
                }
                let is_early = is_early && kind.as_deref() == Some(RING_EVENT);
                let rings = &active.early_rings;
                if !is_early || !rings.may(&info.sender, Instant::now(), RINGS_A_MINUTE, MINUTE) {
                    tracing::warn!("Ignored a call message: {reason}");
                    continue;
                }
                let (engine, active, raw) = (engine.clone(), active.clone(), message.raw);
                active.clone().spawn(async move {
                    let is_there = async {
                        let mut asked = false;
                        while !is_in_the_chat_of(&active.client, &raw, &info.sender, &mut asked)
                            .await
                        {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    };
                    let is_there = tokio::time::timeout(RING_WAITS, is_there).await.is_ok();
                    let ring = Box::pin(engine.receive(&active, Some(RING_EVENT), &raw, &info));
                    if !is_there {
                        tracing::warn!("Someone rang who isn't in that chat");
                    } else if let Err(reason) = ring.await {
                        tracing::warn!("Ignored a call message: {reason}");
                    }
                });
            }
        });
    }

    /// A message about a call, from a device that its owner approved.
    async fn receive(
        &self,
        active: &Arc<Active>,
        kind: Option<&str>,
        raw: &Raw<AnyToDeviceEvent>,
        info: &EncryptionInfo,
    ) -> Result<(), &'static str> {
        if !matches!(
            info.verification_state,
            VerificationState::Verified
                | VerificationState::Unverified(VerificationLevel::UnverifiedIdentity)
        ) {
            return Err("its device isn’t approved");
        }
        let sender = Member {
            user: info.sender.clone(),
            device: info.sender_device.clone().ok_or("its device isn’t known")?,
        };
        if crate::devices::is_out(&active.client, &sender.user, &sender.device).await {
            return Err("its device was removed");
        }
        if sender.user == *active.client.user_id().ok_or("nobody is signed in")? {
            let encryption = active.client.encryption();
            let device = encryption.get_device(&sender.user, &sender.device).await;
            let Ok(Some(device)) = device else {
                return Err("its device isn’t known");
            };
            if is_unclear(&active.client, &device).await {
                return Err("the user hasn’t said that its device is theirs");
            }
        }
        // They're looked at one by one, and somebody else's ring can be behind them. What a device says that was removed
        // doesn't count, or it could silence the others of the same person.
        let words = &active.call_words;
        if !words.may(&sender.user, Instant::now(), WORDS_A_MINUTE, MINUTE) {
            return Err("its sender says too much");
        }
        let malformed = "it has the wrong form";
        let room = raw
            .get_field::<Value>("content")
            .ok()
            .flatten()
            .and_then(|content| serde_json::from_value::<OwnedRoomId>(content["room"].clone()).ok())
            .ok_or(malformed)?;
        let room = active.client.get_room(&room).ok_or(NO_CHAT)?;
        if room.state() != RoomState::Joined {
            return Err(NOT_HERE);
        }
        let joined = room.get_member_no_sync(&sender.user).await.ok().flatten();
        if joined.is_none_or(|member| *member.membership() != MembershipState::Join) {
            return Err(NOT_THEY);
        }
        // Somebody new may not be known here yet, and this can wait a moment for the word on them.
        let _ = tokio::time::timeout(MESSAGE_TAKES / 2, crate::let_in::strangers(&room)).await;
        // Someone may have taken their place, and the user hasn't looked yet.
        if self.is_changed(&room, &sender.user).await {
            return Err("its sender’s identity changed");
        }

        match kind {
            Some(KEY_EVENT) => {
                let message = raw.get_field("content").ok().flatten().ok_or(malformed)?;
                self.receive_key(active, &room, message, &sender).await
            }
            Some(ASK_EVENT) => {
                let ask: KeyAsk = raw.get_field("content").ok().flatten().ok_or(malformed)?;
                // Without waiting: the next message may be a key or a call.
                let (engine, active) = (self.clone(), active.clone());
                tokio::spawn(async move { engine.answer_ask(&active, ask, sender).await });
                Ok(())
            }
            Some(RING_EVENT) => {
                let ring: Ring = raw.get_field("content").ok().flatten().ok_or(malformed)?;
                if sender.user == room.own_user_id() {
                    return Ok(());
                }
                if ring.until <= there_at_least() {
                    return Err("it rang earlier, and that is over");
                }
                if active.client.is_user_ignored(&sender.user).await {
                    return Err("its sender is blocked");
                }
                let rings = &active.rings;
                if !rings.may(&sender.user, Instant::now(), RINGS_A_MINUTE, MINUTE) {
                    return Err("its sender rings too often");
                }
                tracing::info!("Someone rings");
                // Without waiting here: the next message may be a key.
                let engine = self.clone();
                active.spawn(async move { Box::pin(engine.ring_here(&room, ring, &sender)).await });
                Ok(())
            }
            Some(DECLINE_EVENT) => {
                let declined: Declined =
                    raw.get_field("content").ok().flatten().ok_or(malformed)?;
                let own = active.client.user_id();
                note_over(&OVER, declined.event.clone(), &sender.user, own);
                self.emit(
                    "calls.declined",
                    json!({
                        "room": room.room_id(), "event": declined.event, "by": sender.user,
                        "me": sender.user == room.own_user_id(),
                    }),
                );
                Ok(())
            }
            _ => Err(malformed),
        }
    }

    /// Ring for a call that its caller is really in.
    async fn ring_here(&self, room: &Room, ring: Ring, caller: &Member) {
        let is_there = |one: &InCall| one.member == *caller && one.call == ring.call;
        let is_there = async {
            while !everyone_in_calls(room)
                .await
                .is_ok_and(|all| all.iter().any(is_there))
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        // The news of the chat can be far behind the ring, as on a slow device. They come over
        // different connections.
        let asks = async {
            loop {
                tokio::time::sleep(RING_ASKS_EVERY).await;
                ask_about(room, caller).await;
            }
        };
        let is_there = async {
            tokio::select! {
                () = is_there => (),
                () = asks => (),
            }
        };
        let is_there = crate::long("who rings", Box::pin(is_there));
        if tokio::time::timeout(RING_WAITS, is_there).await.is_err() {
            tracing::warn!("Someone rang without a call");
            return;
        }
        // Who was taken out while the app was closed can ring before that is heard here.
        if let Ok(active) = self.active().await
            && !active.news.are_here(&active.client).await
        {
            let knows = Box::pin(active.news.ask_who_is_there(room)).await;
            if !knows && !active.news.wait(&active.client).await {
                tracing::warn!("Someone rang, and the server doesn't say who is in that chat");
                return;
            }
            let member = room.get_member_no_sync(&caller.user).await.ok().flatten();
            if member.is_none_or(|member| *member.membership() != MembershipState::Join) {
                tracing::warn!("Someone rang who isn't in that chat any more");
                return;
            }
        }
        let name = crate::long("the name of a chat", crate::rooms::name(room)).await;
        // Meanwhile this person can have declined on another device, or the caller gave up. Whoever
        // hears that before it rings has nothing to stop.
        let ends_it = |user: &UserId| *user == caller.user || user == room.own_user_id();
        let is_over = [&OVER, &EARLY_OVER].into_iter().any(|over| {
            let over = over.lock().expect("not poisoned");
            over.iter()
                .any(|(event, by)| *event == ring.event && ends_it(by))
        });
        // And the user can have blocked them on another device.
        let is_over = is_over || room.client().is_user_ignored(&caller.user).await;
        if is_over || ring.until <= there_at_least() {
            tracing::info!("It rang, and that is over");
            return;
        }
        tracing::info!("It rings");
        // Don't trust a far-off end.
        let latest = now() + RING_FOR.as_millis() as u64;
        self.emit(
            "calls.ringing",
            json!({
                "room": room.room_id(),
                "room_name": name,
                "event": ring.event,
                "call": ring.call,
                "from": caller.user,
                "me": room.own_user_id(),
                "video": ring.video,
                "until": here(ring.until.min(latest)),
                // By the server's clock, as the times when people came into the call.
                "began": ring.until.min(latest).saturating_sub(RING_FOR.as_millis() as u64),
            }),
        );
    }

    async fn receive_key(
        &self,
        active: &Active,
        room: &Room,
        message: KeyMessage,
        sender: &Member,
    ) -> Result<(), &'static str> {
        if message.index >= KEY_SLOTS
            || STANDARD.decode(&message.key).map(|key| key.len()) != Ok(32)
        {
            return Err("it has the wrong form");
        }
        // In the interface it may still be connecting.
        let open = active.call.lock().await.clone();
        let is_here = |open: &Arc<OpenCall>| {
            open.room.room_id() == room.room_id()
                && open.call == message.call
                && message.visits.contains(&open.visit)
        };
        let open = open.filter(is_here).ok_or("it’s for another call")?;
        if !open.is_newest(sender, message.made) {
            return Err("there is a newer key already");
        }
        self.emit_key(
            room,
            &message.call,
            sender,
            message.index,
            &message.key,
            None,
        );
        Ok(())
    }
}

/// Says that one of several streams has something new. Two quick changes can be one signal.
///
/// Each stream has a task of its own. `stream::select` asks them only when somebody asks it. If one of
/// them was just reading from the app's storage then, it held on to its turn there for as long as
/// nobody asked, and whoever should have asked could be waiting for that turn: the app stood still.
struct Signals {
    tell: tokio::sync::mpsc::Sender<()>,
    told: tokio::sync::mpsc::Receiver<()>,
    tasks: tokio::task::JoinSet<()>,
}

impl Default for Signals {
    fn default() -> Self {
        let (tell, told) = tokio::sync::mpsc::channel(1);
        Self {
            tell,
            told,
            tasks: Default::default(),
        }
    }
}

impl Signals {
    fn follow<T>(&mut self, stream: impl futures_util::Stream<Item = T> + Send + 'static) {
        let tell = self.tell.clone();
        self.tasks.spawn(async move {
            let mut stream = std::pin::pin!(stream);
            while stream.next().await.is_some() {
                // If it's full, whoever listens hasn't looked yet.
                let _ = tell.try_send(());
            }
        });
    }

    async fn next(&mut self) {
        let _ = self.told.recv().await;
    }
}

/// Afterwards `devices` holds those that it didn't reach.
/// The ticket service said no. Only one that isn't there means that the server has no calls: it can start
/// anew, or wait for the chat server, and be back in a moment.
fn no_ticket(status: StatusCode) -> Error {
    match status.as_u16() {
        429 => Error::new("slow_down", "Too many tries. Wait a little and try again."),
        500..600 => Error::new(
            "offline",
            "The server isn’t ready for calls right now. Try again in a moment.",
        ),
        400 | 401 | 403 => Error::new(
            "forbidden",
            "The server didn’t let this device into the call. Try again in a moment.",
        ),
        _ => Error::new("calls_unavailable", "Calls aren’t set up on this server."),
    }
}

pub(crate) async fn send_to(
    encryption: &Encryption,
    kind: &str,
    content: &Raw<AnyToDeviceEventContent>,
    devices: &mut Vec<Device>,
) {
    let strategy = CollectStrategy::IdentityBasedStrategy;
    let sent = encryption
        .encrypt_and_send_raw_to_device(devices.iter().collect(), kind, content.clone(), strategy)
        .await;
    match sent {
        Ok(missed) => devices.retain(|device| {
            let is_this = |(user, id): &(OwnedUserId, OwnedDeviceId)| {
                user == device.user_id() && id == device.device_id()
            };
            missed.iter().any(is_this)
        }),
        Err(error) => tracing::warn!("{kind} wasn't sent: {error}"),
    }
    if !devices.is_empty() {
        tracing::warn!("{kind} didn't reach {} devices", devices.len());
    }
}

/// A device that says in the chat that it's in a call.
#[derive(Clone, Debug)]
struct InCall {
    /// When the server got to know it, in milliseconds since 1970. What the
    /// device itself says about the time could be anything.
    since: u64,
    member: Member,
    call: String,
    visit: Option<String>,
}

/// Who is in the call in this chat, oldest first, and which call it is.
async fn leave_forgotten_calls(active: &Active, news: Option<BTreeSet<OwnedRoomId>>) {
    let (Some(user), Some(device)) = (active.client.user_id(), active.client.device_id()) else {
        return;
    };
    let me = Member {
        user: user.to_owned(),
        device: device.to_owned(),
    };
    for room in active.client.joined_rooms() {
        if news
            .as_ref()
            .is_some_and(|all| !all.contains(room.room_id()))
        {
            continue;
        }
        // Nobody joins or leaves meanwhile.
        let _turn = active.joining.turn.lock().await;
        let open = active.call.lock().await.clone();
        if open.is_some_and(|open| open.room.room_id() == room.room_id()) {
            continue;
        }
        let there = everyone_in_calls(&room).await;
        if !there.is_ok_and(|all| all.iter().any(|one| one.member == me)) {
            continue;
        }
        tracing::warn!("Leaving a call that this device isn't in any more");
        let key = state_key(&me);
        let leave = room.send_state_event_raw(CALL_MEMBER, &key, json!({}));
        let _ = tokio::time::timeout(LEAVE_WITHIN, leave.into_future()).await;
    }
}

/// Whether the server has our own word that we're in this call. If it can't be found out, yes.
async fn stands_there(open: &OpenCall) -> bool {
    let key = state_key(&open.me);
    let kind = StateEventType::from(CALL_MEMBER);
    match open.room.get_state_event(kind, &key).await {
        Ok(Some(RawAnySyncOrStrippedState::Sync(event))) => {
            let event = event.deserialize_as_unchecked().unwrap_or_default();
            in_call(&event).is_some_and(|one| {
                one.member == open.me
                    && one.call == open.call
                    && one.visit.as_ref() == Some(&open.visit)
            })
        }
        Ok(_) => false,
        Err(_) => true,
    }
}

/// It ends with the call.
fn keep(open: &OpenCall, task: AbortHandle) {
    let mut tasks = open.tasks.lock().expect("not poisoned");
    tasks.retain(|task| !task.is_finished());
    tasks.push(task);
}

/// Whether the user hasn't said yet that this device of theirs is one, while another one was removed.
async fn is_unclear(client: &matrix_sdk::Client, device: &Device) -> bool {
    if Some(device.user_id()) != client.user_id() {
        return false;
    }
    let unclear = crate::devices::unclear(client).await;
    unclear.map_or(true, |unclear| unclear(&crate::devices::mark(device)))
}

/// Somebody may have to go from the call that this device is in, whatever chat that is in.
pub(crate) async fn look_again(active: &Active) {
    if let Some(open) = active.call.lock().await.as_ref() {
        open.look.notify_one();
    }
}

/// Whether someone is in a call there.
pub(crate) async fn goes_on(room: &Room) -> bool {
    // Not the library's answer. It compares the end of each membership with the clock of this
    // device, counts those who were taken out of the chat, or left it, in the middle of the call,
    // and doesn't count those whose entry someone else wrote over.
    let all = everyone_in_calls(room).await;
    all.is_ok_and(|all| !all.is_empty())
}

fn of_call(all: &[InCall], call: &str) -> Vec<Member> {
    let here = all.iter().filter(|one| one.call == call);
    here.map(|one| one.member.clone()).collect()
}

fn visits<T>(all: &[InCall], call: &str, members: &BTreeMap<Member, T>) -> Visits {
    let here = all.iter().filter(|one| one.call == call);
    here.filter(|one| members.contains_key(&one.member))
        .map(|one| (one.member.clone(), one.visit.clone()))
        .collect()
}

/// The call that a device in `mine`, which started at `started`, belongs in. It
/// goes to an older one only if both started at the same moment. Nobody can
/// call it away later.
fn right_call<'a>(all: &'a [InCall], mine: &'a str, started: u64) -> &'a str {
    match all.first() {
        Some(oldest) if oldest.since <= started && started - oldest.since <= SAME_MOMENT => {
            &oldest.call
        }
        _ => mine,
    }
}

/// Whether this user has been in a call there since then, on any device. What says that they were in one
/// stays, empty, when they leave.
pub(crate) async fn was_in_one_since(room: &Room, then: u64) -> bool {
    let events = room
        .get_state_events(StateEventType::from(CALL_MEMBER))
        .await;
    events.unwrap_or_default().into_iter().any(|event| {
        let RawAnySyncOrStrippedState::Sync(event) = event else {
            return false;
        };
        let sender = event.get_field::<OwnedUserId>("sender").ok().flatten();
        if sender.as_deref() != Some(room.own_user_id()) {
            return false;
        }
        let Some(came) = came_at(&event) else {
            return false;
        };
        // Two people can call each other, and then the first one was in it before the other one's call came. Somebody who
        // had given up by then missed it.
        let content = event.get_field::<Value>("content").ok().flatten();
        let changed = event.get_field::<u64>("origin_server_ts").ok().flatten();
        let is_in = content.is_some_and(|content| content != json!({}));
        came >= then || came.saturating_add(SAME_MOMENT) >= then && (is_in || changed >= Some(then))
    })
}

/// When they were in it for sure. What says that they left can come long after that: the server says it
/// for somebody whose app was closed.
fn came_at(event: &Raw<AnySyncStateEvent>) -> Option<u64> {
    let said = event.get_field::<u64>("origin_server_ts").ok().flatten();
    let content = event.get_field::<Value>("content").ok().flatten();
    if content.is_some_and(|content| content != json!({})) {
        return said;
    }
    let unsigned = event.get_field::<Value>("unsigned").ok().flatten();
    let before = unsigned.and_then(|all| all["prev_content"]["created_ts"].as_u64());
    before.or(said)
}

async fn everyone_in_calls(room: &Room) -> Result<Vec<InCall>> {
    let events = room
        .get_state_events(StateEventType::from(CALL_MEMBER))
        .await?;
    let events = events.into_iter().filter_map(|event| match event {
        RawAnySyncOrStrippedState::Sync(event) => event.deserialize_as_unchecked().ok(),
        _ => None,
    });
    let mut all: Vec<_> = with_what_the_server_said(room.room_id(), events.collect())
        .iter()
        .filter_map(|event| last_word(room.room_id(), event))
        .filter(|one| one.since.saturating_add(stale_after()) >= now())
        .collect();
    // As in nearly every chat.
    if all.is_empty() {
        return Ok(all);
    }
    let joined: HashSet<_> = crate::rooms::who_is_here(room).await?.into_iter().collect();
    let intruders = crate::rooms::intruders(room).await?;
    let strangers = crate::let_in::strangers_in_time(room).await?;
    // Neither is a device of one's own that was removed, or is being removed.
    let mut out = room.client().encryption().who_is_kept_out().await?;
    out.extend(crate::devices::on_their_way_out(&room.client()).await?);
    all.retain(|one| {
        let Member { user, device } = &one.member;
        let is_out = user == room.own_user_id() && out.contains(device);
        joined.contains(user) && !intruders.contains(user) && !strangers.contains(user) && !is_out
    });
    let gone = without_a_device(room, &all).await;
    all.retain(|one| !gone.contains(&one.member));
    all.sort_by(|a, b| (a.since, &a.member).cmp(&(b.since, &b.member)));
    Ok(all)
}

/// Whose device isn't among its owner's any more. Somebody who loses a phone in a call and removes it says no
/// goodbye there, and the server takes its own back with the device: the call would go on for hours. The list
/// of somebody's devices can be a moment behind, so whoever just came counts.
async fn without_a_device(room: &Room, all: &[InCall]) -> HashSet<Member> {
    const KNOWN_BY_THEN: u64 = 2 * 60 * 1000;
    let client = room.client();
    let (encryption, now) = (client.encryption(), crate::clock::there());
    let mut gone = HashSet::new();
    for InCall { since, member, .. } in all {
        if Some(&*member.user) == client.user_id() || since.saturating_add(KNOWN_BY_THEN) > now {
            continue;
        }
        let device = encryption.get_device(&member.user, &member.device).await;
        // If it can't be read right now, nobody knows.
        if matches!(device, Ok(None)) {
            // Or whoever it is hasn't been asked about here yet, right after this person came into the group.
            let theirs = encryption.get_user_devices(&member.user).await;
            if theirs.is_ok_and(|theirs| theirs.keys().next().is_some()) {
                gone.insert(member.clone());
            }
        }
    }
    gone
}

/// The calls that somebody declined or gave up, by the event that rang, and who did it.
static OVER: std::sync::Mutex<VecDeque<(OwnedEventId, OwnedUserId)>> =
    std::sync::Mutex::new(VecDeque::new());
/// The same from before the news of their chat came. Anybody can say that, so they push out nothing above.
static EARLY_OVER: std::sync::Mutex<VecDeque<(OwnedEventId, OwnedUserId)>> =
    std::sync::Mutex::new(VecDeque::new());
const MOST_OVER: usize = 50;
const OVER_EACH: usize = 5;

/// What the server said about someone who rang, before the chat did, by chat and state key.
static SAID: LazyLock<std::sync::Mutex<HashMap<(OwnedRoomId, String), (Instant, Value)>>> =
    LazyLock::new(Default::default);

async fn ask_about(room: &Room, caller: &Member) {
    let key = state_key(caller);
    let kind = StateEventType::from(CALL_MEMBER);
    let mut ask =
        get_state_event_for_key::v3::Request::new(room.room_id().to_owned(), kind, key.clone());
    ask.format = get_state_event_for_key::v3::StateEventFormat::Event;
    let event = match room.client().send(ask).await {
        Ok(answer) => serde_json::from_str::<Value>(answer.event_or_content.get()),
        Err(error) => return tracing::info!("Couldn't ask who calls: {error}"),
    };
    let Ok(event) = event else { return };
    if event["state_key"].as_str() != Some(&*key) || event["type"].as_str() != Some(CALL_MEMBER) {
        return;
    }
    let mut said = SAID.lock().expect("not poisoned");
    said.retain(|_, (since, _)| since.elapsed() < HOLDS_FOR);
    said.insert((room.room_id().to_owned(), key), (Instant::now(), event));
}

/// The newer one of both holds. Only for a while, since nothing would take it back if the chat
/// never got any further.
fn with_what_the_server_said(room: &RoomId, mut events: Vec<Value>) -> Vec<Value> {
    let said = SAID.lock().expect("not poisoned");
    for ((_, key), (since, event)) in said.iter().filter(|((chat, _), _)| *chat == *room) {
        if since.elapsed() >= HOLDS_FOR {
            continue;
        }
        let time = |event: &Value| event["origin_server_ts"].as_u64();
        match events.iter_mut().find(|one| one["state_key"] == **key) {
            Some(one) if time(one) < time(event) => *one = event.clone(),
            Some(_) => (),
            None => events.push(event.clone()),
        }
    }
    events
}

/// What each device in a call last said about itself, by chat and state key.
static LAST_WORDS: LazyLock<std::sync::Mutex<HashMap<(OwnedRoomId, String), InCall>>> =
    LazyLock::new(Default::default);

/// Everyone in a chat may write about their own part in a call, and the server lets them write over
/// that of others too. That takes nobody out: what the device itself said last still holds.
fn last_word(room: &RoomId, event: &Value) -> Option<InCall> {
    let key = event["state_key"].as_str()?;
    let place = (room.to_owned(), key.to_owned());
    let mut words = LAST_WORDS.lock().expect("not poisoned");
    let sender = event["sender"].as_str()?;
    // An admin can delete an entry as they can delete a message. It still has the name of whoever wrote it then.
    let deleted_by = event["unsigned"]["redacted_because"]["sender"].as_str();
    if deleted_by.is_some_and(|who| who != sender) {
        return words.get(&place).cloned();
    }
    if key.starts_with(&format!("_{sender}_")) {
        let now = in_call(event);
        match &now {
            Some(now) => drop(words.insert(place, now.clone())),
            None => drop(words.remove(&place)),
        }
        return now;
    }
    // The server passes on what stood there before.
    let before = &event["unsigned"];
    let known = words.get(&place).cloned();
    let own = before["prev_sender"]
        .as_str()
        .is_some_and(|sender| key.starts_with(&format!("_{sender}_")));
    if !own {
        return known;
    }
    let before = in_call(&json!({
        "state_key": key,
        "sender": before["prev_sender"],
        "content": before["prev_content"],
        // Nobody knows when it began. It isn't the call that everyone goes to.
        "origin_server_ts": event["origin_server_ts"],
    }));
    // That is what the device said last, also if we heard something else before, like that it's in.
    match (known, before) {
        (Some(known), Some(before)) if known.call == before.call && known.visit == before.visit => {
            Some(known)
        }
        (_, before) => {
            match &before {
                Some(before) => drop(words.insert(place, before.clone())),
                None => drop(words.remove(&place)),
            }
            before
        }
    }
}

fn in_call(event: &Value) -> Option<InCall> {
    let content = &event["content"];
    let member = Member {
        user: serde_json::from_value(event["sender"].clone()).ok()?,
        device: content["device_id"].as_str()?.into(),
    };
    // Nobody can put someone else into a call.
    (event["state_key"].as_str() == Some(&*state_key(&member))).then_some(InCall {
        since: event["origin_server_ts"].as_u64()?,
        member,
        call: content["io.github.orion2809.call"].as_str()?.to_owned(),
        visit: content["io.github.orion2809.visit"]
            .as_str()
            .map(ToOwned::to_owned),
    })
}

fn membership(open: &OpenCall) -> Value {
    json!({
        "application": "m.call",
        "call_id": "",
        "scope": "m.room",
        "device_id": open.me.device,
        "expires": STALE_AFTER,
        "created_ts": now(),
        "focus_active": { "type": "livekit", "focus_selection": "oldest_membership" },
        "foci_preferred": [],
        "io.github.orion2809.call": open.call,
        "io.github.orion2809.visit": open.visit,
    })
}

/// Whether a server says that it has no delayed events, or allows none as long as ours.
fn unknown_to_the_server(error: &matrix_sdk::Error) -> bool {
    let matrix_sdk::Error::Http(error) = error else {
        return false;
    };
    error
        .as_client_api_error()
        .is_some_and(|error| matches!(error.status_code.as_u16(), 400 | 404 | 405 | 501))
}

fn state_key(member: &Member) -> String {
    format!("_{}_{}_m.call", member.user, member.device)
}

/// Whether somebody may be called is the same question as whether they may be written to, but
/// nothing was sent.
fn as_of_a_call(mut error: Error) -> Error {
    if error.code == "no_keys" {
        error.message = "They have no device right now that could take a call. They may have signed out everywhere. Try again later.".into();
    } else if let Some(why) = error.message.strip_prefix("Not sent: ") {
        error.message = format!("No call: {why}");
    }
    error
}

/// The LiveKit room. It can't be guessed from outside of the chat, and
/// doesn't tell LiveKit which chat it is.
fn call_name(room: &Room, call: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"nacre call\0");
    hash.update(room.room_id().as_bytes());
    hash.update(b"\0");
    hash.update(call.as_bytes());
    URL_SAFE_NO_PAD.encode(hash.finalize())
}

fn random_name() -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&random_secret()[..16])
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{room_id, user_id};

    use super::*;

    #[test]
    fn what_the_user_declined_isnt_pushed_out() {
        let over = std::sync::Mutex::new(VecDeque::new());
        let own = user_id!("@me:x");
        let say = |n: usize, by: &UserId| {
            let event = format!("$e{n}").try_into().unwrap();
            note_over(&over, event, by, Some(own));
        };
        say(0, own);
        for n in 1..200 {
            say(n, &UserId::parse(format!("@u{}:x", n % 40)).unwrap());
        }
        let over = over.lock().unwrap();
        assert_eq!(over.len(), MOST_OVER);
        assert!(over.iter().any(|(event, by)| event == "$e0" && by == own));
    }

    #[test]
    fn a_ticket_service_that_starts_anew_isnt_a_server_without_calls() {
        let code = |status| no_ticket(StatusCode::from_u16(status).unwrap()).code;
        assert_eq!([502, 503, 504].map(code), ["offline"; 3]);
        assert_eq!(code(429), "slow_down");
        assert_eq!(code(404), "calls_unavailable");
        // It is there, and only said no to this device.
        assert_eq!([400, 401, 403].map(code), ["forbidden"; 3]);
    }

    #[test]
    fn whoever_answers_goes_to_the_caller_and_nowhere_else() {
        let is_in = |user: &UserId, call: &str| InCall {
            since: 1,
            member: Member {
                user: user.to_owned(),
                device: "PHONE".into(),
            },
            call: call.to_owned(),
            visit: None,
        };
        let [ann, ben, max] = [
            user_id!("@ann:x.org"),
            user_id!("@ben:x.org"),
            user_id!("@max:x.org"),
        ];
        let rang = |call: &str| Answers {
            call: Some(call.to_owned()),
            from: Some(ann.to_owned()),
            only: true,
        };
        let all = [is_in(max, "theirs"), is_in(ben, "first")];
        assert_eq!(rang("first").lead_to(&all).as_deref(), Some("first"));
        // Ann has given up, and Max stands in a call of their own.
        assert_eq!(rang("second").lead_to(&all), None);
        // Two called at the same moment, and Ann went over to the other call.
        let all = [is_in(ben, "older"), is_in(ann, "older")];
        assert_eq!(rang("second").lead_to(&all).as_deref(), Some("older"));
        // Nobody rang: whoever joins comes to the one that is on.
        let joins = Answers {
            call: None,
            from: None,
            only: false,
        };
        assert_eq!(joins.lead_to(&all).as_deref(), Some("older"));
        assert_eq!(joins.lead_to(&[]), None);
    }

    /// With `stream::select` in place of `Signals`, the last line never gets its turn.
    #[tokio::test]
    async fn whoever_listens_for_signals_gets_a_turn_at_the_storage() {
        let storage = Arc::new(tokio::sync::Mutex::new(()));
        let read = |storage: Arc<tokio::sync::Mutex<()>>| async move { drop(storage.lock().await) };
        let busy = storage.clone().lock_owned().await;
        let mut signals = Signals::default();
        for _ in 0..2 {
            signals.follow(futures_util::stream::once(read(storage.clone())));
        }
        let first = tokio::time::timeout(Duration::from_millis(50), signals.next()).await;
        assert!(first.is_err());
        drop(busy);
        signals.next().await;
        let turn = tokio::time::timeout(Duration::from_secs(5), storage.lock()).await;
        assert!(turn.is_ok());
    }

    #[test]
    fn nobody_takes_someone_else_out_of_a_call() {
        let room = room_id!("!calls:example.org");
        let bens = "_@ben:example.org_PHONE_m.call";
        let there = json!({ "device_id": "PHONE", "io.github.orion2809.call": "one" });
        let word = |sender: &str, content: &Value, unsigned: Value| {
            let event = json!({
                "sender": sender, "state_key": bens, "origin_server_ts": 5,
                "content": content, "unsigned": unsigned,
            });
            last_word(room, &event).map(|one| one.member.user.to_string())
        };
        let (ben, eve) = ("@ben:example.org", "@eve:example.org");
        // Not seen before, but the server says what stood there.
        let before = json!({ "prev_sender": ben, "prev_content": there });
        assert_eq!(word(eve, &json!({}), before).as_deref(), Some(ben));
        assert_eq!(word(eve, &there, json!({})).as_deref(), Some(ben));
        assert_eq!(word(ben, &json!({}), json!({})), None);
        assert_eq!(word(eve, &there, json!({})), None);

        assert_eq!(word(ben, &there, json!({})).as_deref(), Some(ben));
        for content in [json!({}), json!({ "x": 1 }), there.clone()] {
            assert_eq!(word(eve, &content, json!({})).as_deref(), Some(ben));
        }
        // Ben leaves, or the server says so because Ben's device asked it to.
        assert_eq!(word(ben, &json!({}), json!({})), None);
        assert_eq!(word(eve, &json!({ "x": 2 }), json!({})), None);

        // Ben left, and someone wrote over that before this device heard of it.
        assert!(word(ben, &there, json!({})).is_some());
        let left = json!({ "prev_sender": ben, "prev_content": {} });
        assert_eq!(word(eve, &json!({ "x": 3 }), left), None);
        assert_eq!(word(eve, &json!({ "x": 4 }), json!({})), None);
        // Ben came back meanwhile, and that was written over twice.
        let back = json!({ "prev_sender": ben, "prev_content": there });
        assert!(word(eve, &json!({ "x": 5 }), back).is_some());
        let twice = json!({ "prev_sender": eve, "prev_content": { "x": 5 } });
        assert!(word(eve, &json!({ "x": 6 }), twice).is_some());
    }

    #[test]
    fn a_call_gives_way_only_to_one_that_started_at_the_same_moment() {
        let one = |user: &str, since, call: &str, own_time: Value| {
            let state_key = format!("_@{user}:example.org_PHONE_m.call");
            in_call(&json!({
                "sender": format!("@{user}:example.org"), "state_key": state_key,
                "origin_server_ts": since,
                "content": {
                    "device_id": "PHONE", "created_ts": own_time, "io.github.orion2809.call": call,
                },
            }))
            .unwrap()
        };
        // Whatever a device says about its own time, the server's counts.
        let all = [
            one("ann", 100_000, "first", json!(100_000)),
            one("ben", 103_000, "second", json!(1)),
            one("cat", 160_000, "third", json!(u64::MAX)),
        ];
        assert_eq!(right_call(&all, "first", 100_000), "first");
        assert_eq!(right_call(&all, "second", 103_000), "first");
        assert_eq!(right_call(&all, "third", 160_000), "third");
        // Ann, who started the first call, left. Dan goes on in it.
        assert_eq!(right_call(&all[1..], "first", 100_000), "first");
        assert_eq!(
            right_call(&all, "not in the chat yet", u64::MAX),
            "not in the chat yet"
        );
        assert_eq!(of_call(&all, "third"), [all[2].member.clone()]);

        let other = json!({
            "sender": "@ann:example.org", "state_key": "_@ben:example.org_PHONE_m.call",
            "origin_server_ts": 1,
            "content": { "device_id": "PHONE", "io.github.orion2809.call": "first" },
        });
        assert!(in_call(&other).is_none());
    }

    #[test]
    fn a_ticket_is_for_this_device_and_this_call_only() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let fits = |server: &str, url: &str, sub: &str, room: &str| {
            let claims = json!({ "sub": sub, "video": { "room": room, "roomJoin": true } });
            let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
            let ticket = Ticket {
                url: url.to_owned(),
                token: format!("head.{claims}.signature"),
            };
            ticket.fits(
                &Url::parse(server).unwrap(),
                "@ann:example.org|PHONE",
                "name",
            )
        };
        let (server, media, ann) = (
            "https://matrix.example.org",
            "wss://calls.example.org/",
            "@ann:example.org|PHONE",
        );
        assert!(fits(server, media, ann, "name"));
        assert!(!fits(server, media, "@ben:example.org|PHONE", "name"));
        assert!(!fits(server, media, ann, "another name"));
        assert!(!fits(server, "ws://calls.example.org/", ann, "name"));
        assert!(!fits(
            "http://127.0.0.1:8008",
            "ws://calls.example.org/",
            ann,
            "name"
        ));
        assert!(!fits(server, "calls.example.org", ann, "name"));
        assert!(fits(
            "http://127.0.0.1:8008",
            "ws://127.0.0.1:7880",
            ann,
            "name"
        ));
        let broken = Ticket {
            url: media.to_owned(),
            token: "head.nothing.signature".to_owned(),
        };
        assert!(!broken.fits(&Url::parse(server).unwrap(), ann, "name"));
    }

    #[test]
    fn a_person_rings_a_few_times_a_minute() {
        let (rings, start) = (Lately::default(), Instant::now());
        let may_ring = |user, at| rings.may(user, at, RINGS_A_MINUTE, MINUTE);
        let (ann, ben) = (user_id!("@ann:example.org"), user_id!("@ben:example.org"));
        let after = |seconds| start + Duration::from_secs(seconds);
        assert!((0..5).all(|at| may_ring(ann, after(at))));
        assert!(!may_ring(ann, after(30)));
        assert!(may_ring(ben, after(30)));
        // The first two are more than a minute ago by then.
        assert!((0..2).all(|_| may_ring(ann, after(61))));
        assert!(!may_ring(ann, after(61)));
    }
}
