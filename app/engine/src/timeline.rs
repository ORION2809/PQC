//! Messages: reading, sending, changing them, and the files that go with them.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use eyeball_im::VectorDiff;
use futures_util::{Stream, StreamExt};
use matrix_sdk::{
    Room, RoomMemberships, RoomState,
    attachment::{
        AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail,
    },
    room::{
        RoomMember,
        reply::{EnforceThread, Reply},
    },
    ruma::{
        EventId, OwnedEventId, OwnedRoomId, OwnedTransactionId, OwnedUserId, RoomId, TransactionId,
        UInt, UserId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::{
            Mentions,
            room::{
                MediaSource,
                message::{
                    AddMentions, MessageType, RoomMessageEventContentWithoutRelation,
                    TextMessageEventContent,
                },
            },
        },
        serde::Raw,
    },
    send_queue::SendHandle,
};
use matrix_sdk_base::{
    crypto::{
        olm::{BELONGS_TO, PLACE, PLACES, SALT, answers, fingerprint, is_about},
        types::events::UtdCause,
    },
    store::{ComposerDraft, ComposerDraftType},
};
use matrix_sdk_ui::timeline::{
    AttachmentConfig, AttachmentSource, EmbeddedEvent, EncryptedMessage, EventSendState,
    EventTimelineItem, MsgLikeKind, RoomExt, Timeline, TimelineDetails, TimelineEventItemId,
    TimelineEventShieldState, TimelineEventShieldStateCode, TimelineItem, TimelineItemContent,
    TimelineItemKind, TimelineReadReceiptTracking, VirtualTimelineItem,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{sync::broadcast::error::RecvError, task::AbortHandle};

use crate::{
    Active, Engine, Error, Result,
    disappearing::{self, EXPIRES_IN},
    done, ended,
    flips::What as Flipped,
    names, parse, rooms, sent, timer,
    trust::Keys,
};

/// So much later than now nobody has written anything.
const CLOCK_WAS_AHEAD: u64 = 10_000;

/// How long a message waits for the check of its readers' keys, and when the next one asks again.
const KEYS_WAIT: Duration = Duration::from_secs(4);
const KEYS_AGAIN: Duration = Duration::from_secs(30);

/// How long a message waits, after a break, for what happened meanwhile, and how soon the next one
/// waits again when nothing came.
const NEWS_WAIT: Duration = Duration::from_secs(6);
const NEWS_AGAIN: Duration = Duration::from_secs(30);

/// A message that waited for so long on this device isn't sent by itself any more.
const TOO_LATE: u64 = 7 * 24 * 60 * 60 * 1000;

/// An open chat shows new names at once, and then not again for so long.
const NAMES_PAUSE: Duration = Duration::from_secs(2);

/// Whether this device has heard from the server since the connection last broke. A connection that
/// breaks while it waits for news says so itself, see `Client::heard_after`. Here is what only the app
/// knows: that the device slept, or that a message didn't get through.
///
/// A message that goes out before that can never be opened by someone who joined meanwhile.
pub(crate) struct News {
    /// There was such a break, and nothing came since.
    since: std::sync::Mutex<Option<Instant>>,
    in_vain: std::sync::Mutex<Option<Instant>>,
    /// When the server was asked itself for the devices of the people in a chat.
    asked: std::sync::Mutex<HashMap<OwnedRoomId, Instant>>,
    /// When the last break was over, also by the server's clock.
    over: std::sync::Mutex<Option<(Instant, u64)>>,
}

/// It starts with a break: nobody knows for how long the app was closed.
impl Default for News {
    fn default() -> Self {
        Self {
            since: std::sync::Mutex::new(Some(Instant::now())),
            in_vain: Default::default(),
            asked: Default::default(),
            over: Default::default(),
        }
    }
}

impl News {
    pub(crate) fn missed(&self) {
        *self.since.lock().expect("not poisoned") = Some(Instant::now());
    }

    /// The same right now.
    pub(crate) async fn are_here(&self, client: &matrix_sdk::Client) -> bool {
        self.look_for_a_break(client);
        let since = *self.since.lock().expect("not poisoned");
        let heard = tokio::time::timeout(Duration::ZERO, client.heard_after(since));
        heard.await.is_ok()
    }

    /// The computer slept, and nobody has said so yet. The server answers at least every half a minute.
    fn look_for_a_break(&self, client: &matrix_sdk::Client) {
        let is_silent = client.is_silent_for_long();
        let mut since = self.since.lock().expect("not poisoned");
        // A break from before that nobody has looked at since ended with an answer before this one.
        if is_silent {
            *since = Some(Instant::now());
        }
    }

    /// Without the news the server is asked who is in this chat, and with what devices. Says whether that's known now.
    pub(crate) async fn ask_who_is_there(&self, room: &Room) -> bool {
        if self.just_asked(room.room_id()) {
            // That question may still be under way.
            let _ = rooms::members(room).await;
            return room.are_members_synced();
        }
        room.mark_members_missing();
        // First the list: whoever is new on it can have a new device, too.
        let _ = rooms::members(room).await;
        let _ = room.mark_devices_unknown().await;
        room.are_members_synced()
    }

    /// Says whether this device knows what happened meanwhile.
    pub(crate) async fn wait(&self, client: &matrix_sdk::Client) -> bool {
        self.look_for_a_break(client);
        let break_at = *self.since.lock().expect("not poisoned");
        let in_vain = *self.in_vain.lock().expect("not poisoned");
        // They can have come since a message waited in vain.
        let patience = match in_vain {
            Some(at) if at.elapsed() < NEWS_AGAIN => Duration::ZERO,
            _ => NEWS_WAIT,
        };
        let heard = tokio::time::timeout(patience, client.heard_after(break_at)).await;
        if heard.is_err() {
            if !patience.is_zero() {
                *self.in_vain.lock().expect("not poisoned") = Some(Instant::now());
            }
        } else {
            *self.in_vain.lock().expect("not poisoned") = None;
            let mut since = self.since.lock().expect("not poisoned");
            // There can have been another break by now.
            if *since == break_at && since.take().is_some() {
                let now = (Instant::now(), crate::let_in::right_now());
                *self.over.lock().expect("not poisoned") = Some(now);
            }
        }
        heard.is_ok()
    }

    /// For a message that waited over the break: what another device said meanwhile, such as that the contact is blocked,
    /// has come by now, but it's taken in one by one.
    fn is_just_over_for(&self, written: u64) -> bool {
        const TAKES: Duration = Duration::from_secs(3);
        const WAITED: u64 = 10_000;
        let over = *self.over.lock().expect("not poisoned");
        over.is_some_and(|(at, then)| at.elapsed() < TAKES && written + WAITED < then)
    }

    /// Each message comes here a few times on its way.
    fn just_asked(&self, room: &RoomId) -> bool {
        let mut asked = self.asked.lock().expect("not poisoned");
        asked.retain(|_, at| at.elapsed() < Duration::from_secs(10));
        if asked.contains_key(room) {
            return true;
        }
        asked.insert(room.to_owned(), Instant::now());
        false
    }
}

/// How many different reactions of one person to one message are shown.
const MOST_REACTIONS: usize = 20;
/// The signs of one reaction. A family with its joiners has seven.
const LONGEST_REACTION: usize = 12;
/// Words below a message, like “Not sent”, would look like the app's own. Some emoji are made of letters.
fn has_letters(key: &str) -> bool {
    let is_emoji = |one: char| "ℹⓂ🅰🅱🅾🅿".contains(one);
    key.chars().any(|one| one.is_alphabetic() && !is_emoji(one))
}

/// Who looks at a chat, and whose messages they don't want to see.
///
/// The server says who is blocked, so blocking only hides. The messages stay on the device.
pub(crate) struct Reader {
    own: OwnedUserId,
    blocked: Vec<OwnedUserId>,
    /// They deleted what was said until then, and its keys.
    deleted_until: Option<u64>,
}

impl Reader {
    pub(crate) fn of(room: &Room) -> Self {
        let blocked = room.client().subscribe_to_ignore_user_list_changes().get();
        Self::new(room, blocked)
    }

    fn new(room: &Room, mut blocked: Vec<OwnedUserId>) -> Self {
        let own = room.own_user_id().to_owned();
        blocked.retain(|person| *person != own);
        Self {
            own,
            blocked,
            deleted_until: None,
        }
    }

    /// Who joins, leaves or is removed is news about the chat and stays visible.
    pub(crate) fn hides(&self, sender: &UserId, content: &Value) -> bool {
        !["membership", "state"]
            .map(Value::from)
            .contains(&content["kind"])
            && self.blocked.iter().any(|person| person == sender)
    }

    /// The server hands out what they deleted when they're asked back to a chat. Nothing should open it, and if
    /// something did, it's hidden all the same.
    fn has_deleted(&self, event: &EventTimelineItem, content: &Value) -> bool {
        let Some(until) = self.deleted_until else {
            return false;
        };
        let is = |kinds: &[&str]| kinds.iter().any(|kind| content["kind"] == *kind);
        let came = event.timestamp().get().into();
        // What a message says of itself counts only if it was opened.
        match event.encryption_info().and(event.original_json()) {
            Some(event) if !is(&["membership", "state"]) => {
                crate::gone::is_from_before(Some(until), event, Some(came))
            }
            _ => is(&["undecryptable", "deleted", "emptied"]) && disappearing::sane(came) <= until,
        }
    }
}

static SESSION: AtomicU64 = AtomicU64::new(1);

pub(crate) struct OpenTimeline {
    pub timeline: Arc<Timeline>,
    /// When it was last opened, or needed for something.
    since: std::sync::Mutex<Instant>,
    task: AbortHandle,
}

impl Drop for OpenTimeline {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// So many chats stay open besides the one on the screen, whenever they were looked at: one that
/// something is just forwarded to, and those that someone goes back to.
const STAY_OPEN: usize = 5;
/// For so long every chat stays open. A big file can still be on its way into it.
const OPEN_AT_LEAST: Duration = Duration::from_secs(15 * 60);

/// Which of the open chats to close, going by how long ago each was opened. An open one keeps all of
/// its messages in memory, and the new ones too, so that an app that runs for weeks would grow and
/// grow. Whoever comes back opens it again, which reads what's on the device.
fn left_long_ago(
    open: impl Iterator<Item = (String, Duration)>,
    on_screen: Option<&str>,
) -> Vec<String> {
    let mut all: Vec<_> = open
        .filter(|(room, _)| Some(&**room) != on_screen)
        .collect();
    all.sort_by_key(|(_, ago)| *ago);
    all.into_iter()
        .skip(STAY_OPEN)
        .filter(|(_, ago)| *ago >= OPEN_AT_LEAST)
        .map(|(room, _)| room)
        .collect()
}

/// Inside the encrypted message: it was passed on, and isn't the sender's own words.
const FORWARDED: &str = "io.github.orion2809.forwarded";
/// See `shows_reading` in the SDK.
const LATE: &str = "io.github.orion2809.late";

#[derive(Deserialize)]
struct RoomArg {
    room: OwnedRoomId,
}

#[derive(Deserialize)]
struct One {
    room: OwnedRoomId,
    event: OwnedEventId,
}

#[derive(Deserialize)]
struct Open {
    room: OwnedRoomId,
    /// Only with the newest messages, also if more of them are loaded. A chat that is open all the
    /// time keeps everything that comes, and others decide how much that is.
    #[serde(default)]
    afresh: bool,
}

#[derive(Deserialize)]
struct Send {
    room: OwnedRoomId,
    text: String,
    reply_to: Option<OwnedEventId>,
    #[serde(default)]
    mentions: Vec<OwnedUserId>,
    #[serde(default)]
    forwarded: bool,
    /// The time that the interface showed next to the message, in seconds. 0 is no end.
    disappearing: Option<u64>,
}

#[derive(Deserialize)]
struct SendFile {
    room: OwnedRoomId,
    name: String,
    mime: String,
    /// Base64 of the file.
    data: String,
    caption: Option<String>,
    /// Who is named in the caption.
    #[serde(default)]
    mentions: Vec<OwnedUserId>,
    reply_to: Option<OwnedEventId>,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(default)]
    forwarded: bool,
    /// In milliseconds.
    duration: Option<u64>,
    /// Loudness over time, 0 to 1. Only voice messages have it.
    waveform: Option<Vec<f32>>,
    /// Base64 of a small JPEG made on the device.
    thumbnail: Option<String>,
    thumbnail_width: Option<u32>,
    thumbnail_height: Option<u32>,
    /// As for a text.
    disappearing: Option<u64>,
}

/// A message, by its event or, before it was sent, by its transaction.
#[derive(Deserialize)]
struct MessageArg {
    room: OwnedRoomId,
    event: Option<OwnedEventId>,
    transaction: Option<OwnedTransactionId>,
    text: Option<String>,
    #[serde(default)]
    mentions: Vec<OwnedUserId>,
    key: Option<String>,
    /// Whom the user agreed to: they get it now and didn't get it then.
    #[serde(default)]
    also_to: Vec<OwnedUserId>,
    /// What the message said when its writer began to change it, if the page doesn't have it any more.
    began: Option<String>,
}

impl MessageArg {
    fn id(&self) -> Result<TimelineEventItemId> {
        match (&self.event, &self.transaction) {
            (Some(event), _) => Ok(TimelineEventItemId::EventId(event.clone())),
            (None, Some(id)) => Ok(TimelineEventItemId::TransactionId(id.clone())),
            _ => Err(Error::bad_request("Which message?")),
        }
    }
}

fn not_noted(error: &(dyn std::error::Error + 'static)) -> Error {
    crate::error::of_a_full_disk(error).unwrap_or_else(|| {
        tracing::warn!("What waits to be sent couldn't be changed: {error}");
        Error::new("internal", "That didn’t work. Try again.")
    })
}

impl Engine {
    pub(crate) async fn timeline_command(
        &self,
        command: &str,
        args: Value,
    ) -> Result<Option<Value>> {
        let active = self.active().await?;
        Ok(match command {
            "timeline.open" => {
                let Open { room, afresh } = parse(args)?;
                crate::rooms::is_found(&active.client, &room);
                Some(Box::pin(self.open_timeline(&active, &room, afresh)).await?)
            }
            // Something is done in a chat that nobody looks at. The one on the screen stays as it is.
            "timeline.need" => {
                let RoomArg { room } = parse(args)?;
                let mut timelines = active.timelines.lock().await;
                if let Some(open) = timelines.get(room.as_str()) {
                    *open.since.lock().expect("not poisoned") = Instant::now();
                } else {
                    let known = self.room(&active, &room)?;
                    Box::pin(self.listen(&active, &known, &mut timelines)).await?;
                    self.close_old(&active, &mut timelines);
                }
                done()
            }
            // Whoever answers, looks at or passes on a message that isn't loaded any more doesn't see that it goes.
            "timeline.is_gone" => {
                let One { room, event } = parse(args)?;
                let room = self.room(&active, &room)?;
                let here = crate::disappearing::on_this_device(&room, &event).await;
                let gone = here.as_ref().is_some_and(|here| {
                    let raw = here.raw();
                    crate::disappearing::is_deleted(raw) || crate::disappearing::is_over(raw)
                });
                // A change has no time of its own.
                let gone = gone
                    || match &here {
                        Some(here) => {
                            crate::disappearing::edits_what_is_over(&room, here.raw()).await
                        }
                        None => false,
                    };
                Some(json!(gone))
            }
            "timeline.close" => {
                let RoomArg { room } = parse(args)?;
                let mut timelines = active.timelines.lock().await;
                active
                    .on_screen
                    .lock()
                    .expect("not poisoned")
                    .take_if(|on_screen| *on_screen == room);
                let open = timelines.remove(room.as_str());
                drop(timelines);
                drop(open);
                done()
            }
            // Where something is missing that the server didn't pass on.
            "timeline.missing" => {
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                // Others can go on with their chats while this one looks.
                let open = {
                    let timelines = active.timelines.lock().await;
                    timelines.get(room.room_id().as_str()).cloned()
                };
                let shown = match open {
                    Some(open) => open.timeline.items().await.len(),
                    None => 0,
                };
                let events = crate::missing::newest(&room, shown).await?;
                // A message can have been opened later than it came, when its key was there.
                let mut has_news = false;
                for event in &events {
                    let info = event.encryption_info().map(|info| &**info);
                    has_news |= names::read(&active.client, event.raw(), info).await?;
                }
                for event in crate::missing::who_is_out_once(&events) {
                    let info = event.encryption_info().map(|info| &**info);
                    crate::let_in::read_who_is_out(&room, event.raw(), info).await?;
                }
                let words = events.iter().map(|event| {
                    let info = event.encryption_info().map(|info| &**info);
                    (event.raw(), info)
                });
                has_news |= timer::read(&room, words).await?;
                if has_news {
                    self.somebody_has_a_name(&active);
                }
                Some(serde_json::to_value(
                    crate::missing::in_chat(&room, &events, &self.absences(&active).await).await?,
                )?)
            }
            "timeline.older" => {
                #[derive(Deserialize)]
                struct Older {
                    room: OwnedRoomId,
                    /// Larger steps, when a message from long ago is looked for.
                    far: Option<bool>,
                }
                let Older { room, far } = parse(args)?;
                let timeline = self.timeline(&active, &room).await?;
                let far = far == Some(true);
                let many = if far { 400 } else { 40 };
                let mut older = Box::pin(timeline.paginate_backwards(many)).await;
                // What is on the device comes in the parts that it was stored in, mostly 30 messages or 128, however
                // many are asked for. Somebody waits for one that can be fifty thousand further up.
                let until = tokio::time::Instant::now() + Duration::from_secs(1);
                while far && matches!(older, Ok(false)) && tokio::time::Instant::now() < until {
                    older = Box::pin(timeline.paginate_backwards(many)).await;
                }
                let older = older.map_err(Error::from);
                if older.as_ref().is_err_and(|error| error.code == "forbidden") {
                    // As for a chat that was deleted on another device.
                    drop(timeline);
                    self.look_for_deleted(&active).await;
                }
                let at_start = older?;
                Some(json!({ "at_start": at_start }))
            }
            "timeline.send" => {
                let Send {
                    room,
                    text,
                    reply_to,
                    mentions,
                    forwarded,
                    disappearing,
                } = parse(args)?;
                let is_forwarded = forwarded;
                let timeline = self.timeline_to_write(&active, &room).await?;
                self.may_queue(timeline.room()).await?;
                let text = text.trim_end();
                if says_nothing(text) {
                    return Err(Error::bad_request("There’s nothing to send."));
                }
                must_fit(text, LONGEST)?;
                let content = RoomMessageEventContentWithoutRelation::text_plain(text)
                    .add_mentions(Mentions::with_user_ids(mentions));
                let extra = extra_content(
                    timeline.room(),
                    disappearing,
                    forwarded,
                    reply_to.as_deref(),
                )
                .await?;
                let content = match reply_to {
                    Some(event_id) => {
                        let reply = Reply {
                            event_id,
                            enforce_thread: EnforceThread::MaybeThreaded,
                            add_mentions: AddMentions::Yes,
                        };
                        let event = timeline.room().make_reply_event(content, reply).await;
                        event.map_err(|_| Error::not_found("message"))?.into()
                    }
                    None => content.with_relation(None).into(),
                };
                Box::pin(timeline.send_with_extra_content(content, extra)).await?;
                // What is forwarded was never in the text box. The same words in there are somebody's own.
                if !is_forwarded
                    && let Err(error) = take_out_of_draft(&active, timeline.room(), text).await
                {
                    tracing::warn!("A message that was sent stays in the draft: {error}");
                }
                done()
            }
            "timeline.send_file" => {
                let args: SendFile = parse(args)?;
                // Nobody has to look at the chat while several of them go out.
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                self.may_queue(timeline.room()).await?;
                let message = Box::pin(self.send_file(&timeline, args)).await?;
                Some(json!({ "transaction": message }))
            }
            "timeline.edit" => {
                let args: MessageArg = parse(args)?;
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                self.may_queue(timeline.room()).await?;
                // The first line keeps the spaces it begins with, as when it was sent.
                let text = args.text.as_deref().unwrap_or_default().trim_end();
                if text.is_empty() {
                    return Err(Error::bad_request("An edited message can’t be empty."));
                }
                // A change holds its text twice, for apps that don't know changes.
                let id = args.id()?;
                // One that still waits is only written anew.
                let waits =
                    |id: &TimelineEventItemId| matches!(id, TimelineEventItemId::TransactionId(_));
                if waits(&active.names.newest(id.clone())) {
                    must_fit(text, LONGEST)?;
                } else if must_fit(text, LONGEST / 2).is_err() {
                    return Err(Error::new(
                        "too_long",
                        "This message is too long to be changed. Delete it, and send it again in parts.",
                    ));
                }
                if let TimelineEventItemId::EventId(event) = active.names.newest(id.clone()) {
                    // Another device of this person's changed it meanwhile. That would be undone without a word.
                    if let Some(began) = &args.began
                        && let Some(now) = words_now(timeline.room(), &event).await
                        && now.trim_end() != began.trim_end()
                        && now.trim_end() != text
                    {
                        return Ok(Some(json!({ "changed": now })));
                    }
                    let mut newcomers = rooms::came_after(timeline.room(), &event, true).await?;
                    // One more can have come while the question stood there.
                    newcomers.retain(|user| !args.also_to.contains(user));
                    if !newcomers.is_empty() {
                        return Ok(Some(json!({ "newcomers": newcomers })));
                    }
                    active
                        .they_may_have(timeline.room().room_id(), &event, &args.also_to)
                        .await;
                    // It would go out after this one as soon as it may, and its words would count.
                    active.drop_refused_changes(timeline.room(), &event).await;
                }
                for tries in 0.. {
                    let content = RoomMessageEventContentWithoutRelation::text_plain(text)
                        .add_mentions(Mentions::with_user_ids(args.mentions.clone()));
                    let content = matrix_sdk::room::edit::EditedContent::RoomMessage(content);
                    let id = active.names.newest(id.clone());
                    match timeline.edit(&id, content).await {
                        Err(error) if sent::just_sent(&error) && tries < sent::TRIES => {
                            sent::moment().await;
                        }
                        answer => {
                            answer?;
                            break;
                        }
                    }
                }
                done()
            }
            "timeline.react" => {
                let args: MessageArg = parse(args)?;
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                self.may_queue(timeline.room()).await?;
                let key = args.key.as_deref().unwrap_or_default();
                if key.is_empty() || key.chars().count() > LONGEST_REACTION {
                    return Err(Error::bad_request("Pick an emoji."));
                }
                let id = sent::name_now(&active, &timeline, args.id()?).await;
                active.react(&timeline, &id, key).await?;
                done()
            }
            "timeline.delete" => {
                let args: MessageArg = parse(args)?;
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                match sent::name_now(&active, &timeline, args.id()?).await {
                    TimelineEventItemId::EventId(event) => {
                        active.take_back(timeline.room(), &event).await?;
                    }
                    id => {
                        let content = message_with(&timeline, &id).await;
                        timeline.redact(&id, None).await?;
                        if let Some(content) = content {
                            active.forget_cancelled_files(&content).await;
                        }
                    }
                }
                done()
            }
            "timeline.retry" => {
                let args: MessageArg = parse(args)?;
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                self.may_queue(timeline.room()).await?;
                // Now they may have it, whoever joined until now.
                let goes = match &args.transaction {
                    Some(message) => active.agrees(timeline.room(), message).await,
                    None => false,
                };
                timeline.room().send_queue().set_enabled(true);
                if goes {
                    return Ok(done());
                }
                self.send_handle(&timeline, &args)
                    .await?
                    .unwedge()
                    .await
                    .map_err(|error| not_noted(&error))?;
                done()
            }
            "timeline.cancel" => {
                let args: MessageArg = parse(args)?;
                let timeline = self.timeline_to_write(&active, &args.room).await?;
                // It went just then, and “Don’t send” still means that nobody should read it.
                if let TimelineEventItemId::EventId(event) = active.names.newest(args.id()?) {
                    active.take_back(timeline.room(), &event).await?;
                    return Ok(Some(json!({ "cancelled": true })));
                }
                let handle = self.send_handle(&timeline, &args).await?;
                let content = message_with(&timeline, &args.id()?).await;
                let cancelled = handle.abort().await.map_err(|error| not_noted(&error))?;
                if cancelled && let Some(content) = content {
                    active.forget_cancelled_files(&content).await;
                }
                Some(json!({ "cancelled": cancelled }))
            }
            "timeline.hush_reads" => {
                active.reads.hush(&active.client).await;
                done()
            }
            "timeline.read" => {
                #[derive(Deserialize)]
                struct Read {
                    room: OwnedRoomId,
                    #[serde(default)]
                    quietly: bool,
                    /// Only up to this one, because someone hasn't scrolled any further.
                    event: Option<OwnedEventId>,
                    /// How many after it are still unread.
                    #[serde(default)]
                    left: u64,
                }
                let Read {
                    room,
                    quietly,
                    event: up_to,
                    left,
                } = parse(args)?;
                let timeline = self.timeline(&active, &room).await?;
                // Somebody who is blocked would see when the chat was opened, as often as they change their name there.
                // And what was said on another device last counts, also before this page has heard of it.
                let quietly = quietly || crate::aside::reads_in_silence(&active.client).await;
                // Without read receipts nobody else hears of it. The person's own devices have to,
                // or what was read would count as unread for ever.
                let room = timeline.room();
                // Up to here and no further. What was read without a connection is told later, and
                // more can have arrived by then.
                let newest = match &up_to {
                    Some(event) => Some(event.clone()),
                    None => timeline.latest_event_id().await,
                };
                let Some(event) = newest else {
                    self.flip(&active, room, Flipped::Marked, false).await?;
                    return Ok(done());
                };
                // The receipt can take until the connection is back. A mark that another device set
                // meanwhile stays.
                let pressed = active.flips.of(room.room_id(), Flipped::Marked) == Some(true);
                let marked = pressed || active.reads.is_marked(room);
                let marks = active.reads.marks(room.room_id());
                active
                    .flips
                    .forget(&active.client, room.room_id(), Flipped::Marked)
                    .await;
                self.read(&active, room, event.clone(), left, quietly).await;
                // Who is in the chat can take a moment on a slow line. It counts as read here before that.
                let quietly = quietly || self.reads_quietly(room).await;
                if quietly {
                    active.reads.is_quiet(room, &event);
                }
                let kind = if quietly {
                    ReceiptType::ReadPrivate
                } else {
                    ReceiptType::Read
                };
                if pressed {
                    self.emit("rooms.list", crate::rooms::room_list(&active).await?);
                }
                if !quietly && !active.reads.has_heard() {
                    self.tell_once_more(&active);
                    return Ok(done());
                }
                let told = match up_to {
                    Some(event) => timeline.send_single_receipt(kind, event).await,
                    None => timeline.mark_as_read(kind).await,
                };
                let answer = match told {
                    Ok(_) => match active.reads.marks(room.room_id()) {
                        now if now == marks && !marked => Ok(()),
                        now @ (_, true) if now != marks => {
                            active.reads.mark_anew(room).await;
                            Ok(())
                        }
                        _ => active.reads.flag(room, false).await.map_err(Error::from),
                    },
                    Err(error) => Err(error.into()),
                };
                let later = answer.as_ref().is_err_and(Error::is_for_now);
                if answer
                    .as_ref()
                    .is_err_and(|error| error.code == "forbidden")
                {
                    // This person isn't in it any more, and this device never heard of it.
                    let (engine, account) = (self.clone(), Arc::downgrade(&active));
                    active.spawn(async move {
                        if let Some(active) = account.upgrade() {
                            engine.look_for_deleted(&active).await;
                        }
                    });
                }
                self.heard(&active, room, &event, answer).await?;
                if later {
                    self.tell_once_more(&active);
                }
                done()
            }
            "timeline.typing" => {
                #[derive(Deserialize)]
                struct Typing {
                    room: OwnedRoomId,
                    on: bool,
                }
                let Typing { room, on } = parse(args)?;
                let room = self.room(&active, &room)?;
                // Nor does anybody see it whom nothing is sent to.
                if !on || self.may_queue(&room).await.is_ok() {
                    room.typing_notice(on).await?;
                }
                done()
            }
            // What someone began to write in each chat, for the list of chats.
            "timeline.drafts" => {
                let mut drafts = serde_json::Map::new();
                for room in active.client.joined_rooms() {
                    let draft = room.load_composer_draft(None).await.ok().flatten();
                    if let Some(draft) = draft.filter(|draft| !draft.plain_text.trim().is_empty()) {
                        drafts.insert(room.room_id().to_string(), draft.plain_text.into());
                    }
                }
                Some(Value::Object(drafts))
            }
            "timeline.save_draft" => {
                self.save_draft(args).await?;
                done()
            }
            "timeline.search" => {
                #[derive(Deserialize)]
                struct Search {
                    query: String,
                    room: Option<OwnedRoomId>,
                    /// Somebody is writing it. The next one ends it.
                    #[serde(default)]
                    typed: bool,
                }
                let Search { query, room, typed } = parse(args)?;
                Some(Box::pin(self.search(&active, &query, room, typed)).await?)
            }
            "media.get" => {
                #[derive(Deserialize)]
                struct Get {
                    source: MediaSource,
                    size: Option<u64>,
                    #[serde(default)]
                    unasked: bool,
                    /// Whose picture it is: a person or a chat.
                    of: Option<String>,
                }
                let Get {
                    source,
                    size,
                    unasked,
                    of,
                } = parse(args)?;
                let address = match &source {
                    MediaSource::Plain(url) => Some(url.to_string()),
                    MediaSource::Encrypted(_) => None,
                };
                let bytes = self.file(&active, source, size, unasked).await?;
                if let (Some(url), Some(own)) = (address, active.client.user_id())
                    && !names::is_that_picture(own, of.as_deref(), &url, &bytes)
                {
                    return Err(Error::new("another_picture", "That’s another picture."));
                }
                Some(json!({ "data": STANDARD.encode(bytes) }))
            }
            // The film that was opened last is closed, and isn't here yet.
            "media.stop" => {
                #[derive(Deserialize)]
                struct Stop {
                    source: MediaSource,
                }
                let Stop { source } = parse(args)?;
                active.stop_fetching(&source);
                Some(Value::Null)
            }
            // Which files aren't on this device and only come when someone asks.
            // How large a file can be, if that's known by now.
            "media.limit" => Some(json!(longest_file(&active.client).await)),
            "media.waiting" => Some(json!(active.files_for_later().await)),
            _ => None,
        })
    }

    /// The same for what is written. The interface closes a long chat that isn't on the screen any more, and an
    /// answer can come just then. Nothing that somebody wrote may fail for that.
    async fn timeline_to_write(
        &self,
        active: &Arc<Active>,
        room: &OwnedRoomId,
    ) -> Result<Arc<Timeline>> {
        if let Ok(timeline) = self.timeline(active, room).await {
            return Ok(timeline);
        }
        let known = self.room(active, room)?;
        let mut timelines = active.timelines.lock().await;
        // It can be open again by now, and the interface goes on with that one.
        if !timelines.contains_key(room.as_str()) {
            Box::pin(self.listen(active, &known, &mut timelines)).await?;
        }
        let open = timelines.get(room.as_str()).cloned();
        self.close_old(active, &mut timelines);
        drop(timelines);
        open.map(|open| open.timeline.clone())
            .ok_or_else(|| Error::not_found("chat"))
    }

    async fn timeline(&self, active: &Active, room: &OwnedRoomId) -> Result<Arc<Timeline>> {
        let mut tries = 0;
        loop {
            let open = active.timelines.lock().await.get(room.as_str()).cloned();
            if let Some(open) = open {
                return Ok(open.timeline.clone());
            }
            // The one on the screen is read anew now and then, and isn't there for a moment.
            let is_on_screen = || {
                let on_screen = active.on_screen.lock().expect("not poisoned");
                on_screen.as_ref() == Some(room)
            };
            if tries == 60 || !is_on_screen() {
                return Err(Error::not_found("chat"));
            }
            tries += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn open_timeline(
        &self,
        active: &Arc<Active>,
        room_id: &OwnedRoomId,
        afresh: bool,
    ) -> Result<Value> {
        let room = self.room(active, room_id)?;
        active
            .sync
            .room_list_service()
            .set_room_subscriptions(&[room_id])
            .await;

        *active.on_screen.lock().expect("not poisoned") = Some(room_id.clone());
        let open = match afresh {
            true => active.timelines.lock().await.remove(room_id.as_str()),
            false => None,
        };
        if let Some(open) = open {
            // What is loaded goes only with the last one who holds it. Meanwhile the other chats go on.
            let old = Arc::downgrade(&open.timeline);
            drop(open);
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if old.strong_count() == 0 {
                    break;
                }
            }
        }
        let mut timelines = active.timelines.lock().await;
        let (items, session) = Box::pin(self.listen(active, &room, &mut timelines)).await?;
        // Once more: one that was being closed can have taken it away.
        *active.on_screen.lock().expect("not poisoned") = Some(room_id.clone());
        self.close_old(active, &mut timelines);
        drop(timelines);
        self.hear_the_timer(active, &room);

        let draft = room.load_composer_draft(None).await?;
        let answers = draft.as_ref().and_then(|draft| match &draft.draft_type {
            ComposerDraftType::Reply { event_id } => Some(event_id.clone()),
            _ => None,
        });
        let named = draft.as_ref().map(named_in);
        let draft = draft.map(|draft| draft.plain_text);
        // Without what was read here and the server hasn't heard of yet.
        let mut chat = json!({ "unread": room.num_unread_messages(), "mentions": 0 });
        active.reads.take_off(&room, &mut chat);
        Ok(json!({
            "items": items, "draft": draft, "answers": answers, "named": named, "session": session,
            "unread": chat["unread"],
        }))
    }

    /// Starts to tell the interface what changes in a chat, and gives what is in it now.
    async fn listen(
        &self,
        active: &Arc<Active>,
        room: &Room,
        timelines: &mut HashMap<String, Arc<OpenTimeline>>,
    ) -> Result<(Vec<Value>, u64)> {
        let room_id = room.room_id().to_owned();
        let timeline = match timelines.get(room_id.as_str()) {
            Some(open) => open.timeline.clone(),
            None => {
                let timeline = room
                    .timeline_builder()
                    // The numbers of a new one begin at 0 again, and the interface would take a
                    // message for the one that had its number before.
                    .with_internal_id_prefix(format!(
                        "{}-",
                        SESSION.fetch_add(1, Ordering::Relaxed)
                    ))
                    .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
                    .build();
                Arc::new(Box::pin(timeline).await?)
            }
        };
        // Subscribing again replaces the old listener, so that opening a chat
        // twice (a reload of the interface) starts from a clean snapshot.
        let (items, stream) = timeline.subscribe().await;
        // Tells the interface which snapshot a change belongs to.
        let session = SESSION.fetch_add(1, Ordering::Relaxed);
        let engine = self.clone();
        let mut blocking = active.client.subscribe_to_ignore_user_list_changes();
        let mut renamed = names::news();
        let mut clock = crate::clock::changes();
        let mut reader = Reader::new(room, blocking.next_now());
        reader.deleted_until = crate::gone::deleted_until(room).await;
        let (watched, id, mut shown) = (timeline.clone(), room_id.clone(), items.clone());
        let mut first: Vec<_> = items.iter().map(|item| item_json(item, &reader)).collect();
        let endings = Arc::downgrade(active);
        let task = tokio::spawn(async move {
            let mut stream = std::pin::pin!(stream);
            // Who has a new name, and when the chat may show such names the next time.
            let mut called = BTreeSet::new();
            let mut again = std::pin::pin!(tokio::time::sleep(Duration::ZERO));
            loop {
                let diffs = tokio::select! {
                    diffs = stream.next() => diffs,
                    people = blocking.next() => {
                        let Some(people) = people else { return };
                        // Everything is still there, so hiding it and showing it again is all it takes.
                        let deleted_until = reader.deleted_until;
                        reader = Reader::new(watched.room(), people);
                        reader.deleted_until = deleted_until;
                        Some(vec![VectorDiff::Reset { values: shown.clone() }])
                    }
                    // Each message that goes says when, by the clock here.
                    _ = clock.recv() => Some(vec![VectorDiff::Reset { values: shown.clone() }]),
                    news = renamed.recv() => {
                        match news {
                            Ok((own, who)) if own == reader.own => drop(called.insert(who)),
                            Err(RecvError::Lagged(_)) => {
                                called.extend(shown.iter().filter_map(|item| {
                                    Some(item.as_event()?.sender().to_owned())
                                }));
                            }
                            _ => (),
                        }
                        continue;
                    }
                    // Somebody can call themselves something else with each message.
                    () = &mut again, if !called.is_empty() => {
                        again.as_mut().reset(tokio::time::Instant::now() + NAMES_PAUSE);
                        let called = std::mem::take(&mut called);
                        Some(shown_with(&shown, &called))
                    }
                };
                let Some(diffs) = diffs.map(only_the_last) else {
                    return;
                };
                let new: Vec<_> = diffs.iter().flat_map(new_items).collect();
                // Another device can have deleted what was said until now.
                let is_empty = |item: &&Arc<TimelineItem>| {
                    let content = item.as_event().map(|event| event.content());
                    content.is_some_and(|one| one.is_redacted() || one.is_unable_to_decrypt())
                };
                if new.iter().any(is_empty) {
                    reader.deleted_until = crate::gone::deleted_until(watched.room()).await;
                }
                // The message that one of the others quotes may have come now.
                let ids: HashSet<_> = new
                    .iter()
                    .filter_map(|item| item.as_event()?.event_id())
                    .collect();
                let quoting = shown.iter().filter(|item| {
                    let quoted = item.as_event().and_then(missing_quote);
                    quoted.is_some_and(|quoted| ids.contains(&*quoted))
                });
                fill_quotes(&watched, new.iter().copied().chain(quoting));
                if let Some(active) = endings.upgrade() {
                    active.look_for_keys(watched.room(), diffs.iter().flat_map(new_items));
                    let new = diffs.iter().flat_map(new_items);
                    remember_endings(&active, watched.room(), new).await;
                }
                for diff in &diffs {
                    diff.clone().apply(&mut shown);
                }
                let mut changes: Vec<_> = diffs
                    .into_iter()
                    .map(|diff| change(diff, &reader))
                    .collect();
                let new = changes.iter_mut().filter_map(Value::as_object_mut);
                let new =
                    new.flat_map(|change| change.values_mut())
                        .flat_map(|value| match value {
                            Value::Array(items) => items.iter_mut().collect(),
                            item => vec![item],
                        });
                ended::mark(watched.room(), new).await;
                engine.emit(
                    "timeline.changes",
                    json!({ "room": id, "session": session, "changes": changes }),
                );
            }
        });
        fill_quotes(&timeline, items.iter());
        // The newest first.
        active.look_for_keys(room, items.iter().rev());
        remember_endings(active, room, items.iter()).await;
        ended::mark(room, first.iter_mut()).await;
        let open = OpenTimeline {
            timeline: timeline.clone(),
            since: Instant::now().into(),
            task: task.abort_handle(),
        };
        timelines.insert(room_id.to_string(), Arc::new(open));
        Ok((first, session))
    }

    /// The interface forgets them too, so that they open like any other the next time.
    fn close_old(&self, active: &Active, timelines: &mut HashMap<String, Arc<OpenTimeline>>) {
        let on_screen = active.on_screen.lock().expect("not poisoned").clone();
        let ages = timelines.iter().map(|(room, open)| {
            (
                room.clone(),
                open.since.lock().expect("not poisoned").elapsed(),
            )
        });
        for room in left_long_ago(ages, on_screen.as_ref().map(|room| room.as_str())) {
            timelines.remove(&room);
            self.emit("timeline.closed", json!({ "room": room }));
        }
    }

    /// Tells who is typing in any chat. The server says it once, when somebody begins, so whoever opens
    /// the chat later would never hear of it.
    pub(crate) fn watch_typing(&self, active: &Active) {
        let engine = self.clone();
        active.client.add_event_handler(
            move |event: matrix_sdk::ruma::events::typing::SyncTypingEvent, room: Room| {
                let engine = engine.clone();
                async move {
                    let mut people = event.content.user_ids;
                    let blocked = Reader::of(&room).blocked;
                    let own = room.own_user_id();
                    people.retain(|person| person != own && !blocked.contains(person));
                    engine.emit(
                        "timeline.typing",
                        json!({ "room": room.room_id(), "people": people }),
                    );
                }
            },
        );
    }

    /// Nothing is ever queued for a chat that isn't as it should be, or that
    /// nobody could read.
    pub(crate) async fn may_send(&self, room: &Room) -> Result<()> {
        self.may_send_to(room, rooms::members(room), false).await
    }

    /// The same for what waits in the queue, where it's asked once more before it goes out. On a bad
    /// line nobody should wait long until their message stands in the chat.
    async fn may_queue(&self, room: &Room) -> Result<()> {
        self.may_send_to(room, rooms::members_soon(room), true)
            .await
    }

    async fn may_send_to(
        &self,
        room: &Room,
        members: impl Future<Output = Result<Vec<RoomMember>>>,
        is_asked_again: bool,
    ) -> Result<()> {
        let members = members.await?;
        // The server hears that something is about to be sent when it's asked for keys, and it can put somebody else
        // into the place of this person before it answers.
        let shown = rooms::other_person(room).await;
        let fine = self.is_as_it_should_be(room, members);
        let (fine, keys) = tokio::join!(fine, self.must_have_keys(room));
        match fine {
            // The server has to say who somebody is, and can't be reached. The message waits for it in the queue, and
            // there everything is looked at once more.
            Err(error) if is_asked_again && error.is_for_now() => (),
            fine => fine?,
        }
        keys?;
        if rooms::other_person(room).await != shown {
            return Err(Error::new(
                "other_contact",
                "Who this chat is with has just changed. Look who it is, and send it again.",
            ));
        }
        rooms::remember_contact(room, shown).await
    }

    /// Whoever gets nothing from the user doesn't see either when they look into the chat: somebody who is blocked, whose
    /// identity changed, or whom nobody let in.
    pub(crate) async fn reads_quietly(&self, room: &Room) -> bool {
        if rooms::is_with_blocked(room).await {
            return true;
        }
        // A receipt can't be taken back.
        let Ok(members) = rooms::members_soon(room).await else {
            return true;
        };
        let fine = self.is_as_it_should_be(room, members).await;
        fine.is_err_and(|error| !error.is_for_now())
    }

    /// A message can wait for a connection, and the chat can change meanwhile.
    /// So the same questions are asked again at the moment it goes out.
    pub(crate) fn guard_sending(&self, client: &matrix_sdk::Client) {
        // By then the server can have less to give than when the person pressed “Send”, or it didn't answer
        // that question in time.
        let engine = self.clone();
        client.say_who_was_left_out(Box::new(move |room, people| {
            let engine = engine.clone();
            tokio::spawn(async move {
                if let Err(error) = engine.say_who_cant_read(&room, people).await {
                    tracing::warn!("Somebody can't read a message, and why isn't known: {error}");
                }
            });
        }));
        let engine = self.clone();
        client.set_send_guard(Box::new(move |room, belongs_to, message| {
            let engine = engine.clone();
            Box::pin(async move {
                if let Some(message) = message {
                    return engine.nobody_joined_since(&room, &message).await;
                }
                // The account is only being opened, or was just closed. Nobody has heard yet who went meanwhile.
                let Ok(active) = engine.active().await else {
                    return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
                };
                let mut has_news = true;
                if !active.news.wait(&active.client).await {
                    has_news = false;
                    // The news can take longer than the message. Then the server is asked who is in
                    // this chat, and with what devices, because these couldn't open it otherwise.
                    active.news.ask_who_is_there(&room).await;
                }
                // Another device deleted this chat, and it goes on. What waited here since before that isn't sent any
                // more. It can only go once the queue has put it down.
                let waits = crate::gone::waits_from_before(&room, has_news).await;
                if let Some(crate::gone::Waits::WhoKnows) = waits {
                    return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
                }
                if let Some(crate::gone::Waits::Until(until)) = waits {
                    let (engine, account) = (engine.clone(), Arc::downgrade(&active));
                    active.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        if let Some(active) = account.upgrade() {
                            active.lose_what_waited(&room, until).await;
                            engine.say_what_was_lost(&active).await;
                        }
                    });
                    return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
                }
                let fine = async {
                    let members = rooms::members(&room).await?;
                    engine.is_as_it_should_be(&room, members).await?;
                    let Some((how, message)) = belongs_to else {
                        return Ok(Default::default());
                    };
                    // It can have waited here while somebody deleted the message.
                    if ["m.replace", "m.annotation"].contains(&&*how)
                        && disappearing::here_for_sure(&room, &message)
                            .await?
                            .is_some_and(|message| disappearing::is_deleted(message.raw()))
                    {
                        return Err(Error::new(sent::GONE, "That message was deleted."));
                    }
                    if how == "m.replace" {
                        nothing_newer_elsewhere(&room, &message).await?;
                        engine.nobody_came_since(&room, &message).await?;
                    }
                    what_it_belongs_to(&room, &message, &how).await
                };
                let fine: Result<_> = fine.await;
                fine.map_err(|error| {
                    // Nobody has to press “Try again” for that. Who let somebody in is in the news.
                    // And once the user has signed in again, it goes by itself.
                    let is_later = error.is_for_now() || error.code == "signed_out";
                    if is_later || !has_news && error.code == "not_let_in" {
                        matrix_sdk::send_queue::TRY_AGAIN.to_owned()
                    } else {
                        error.code.to_owned()
                    }
                })
            })
        }));
    }

    /// A change brings all words of the message. It can have waited for the line, and whoever came
    /// meanwhile would get what was said before.
    async fn nobody_came_since(&self, room: &Room, message: &EventId) -> Result<()> {
        let mut newcomers = rooms::came_after(room, message, false).await?;
        if let Ok(active) = self.active().await {
            let place = rooms::place_of(room.room_id(), message);
            let may_have = active.may_have.lock().expect("not poisoned");
            let agreed = may_have.get(&place).map_or(&[][..], Vec::as_slice);
            newcomers.retain(|user| !agreed.contains(user));
        }
        if newcomers.is_empty() {
            return Ok(());
        }
        Err(Error::new(
            sent::NEWCOMERS,
            "Someone joined after this message was sent.",
        ))
    }

    /// The same for a message that waited for the line, or for the user, and whether it waited for too long. “They see what is written from now on, not what
    /// was said before”: whoever let them in was told that.
    async fn nobody_joined_since(
        &self,
        room: &Room,
        message: &TransactionId,
    ) -> Result<Map<String, Value>, String> {
        let fine = Ok(Default::default());
        let Ok(active) = self.active().await else {
            return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
        };
        // Without a queue, or with a clock that is wrong by days, nobody knows when it was written.
        let Ok((waiting, _)) = room.send_queue().subscribe().await else {
            return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
        };
        let one = waiting.iter().find(|one| one.transaction_id == *message);
        let Some(matrix_sdk::send_queue::LocalEchoContent::Event {
            serialized_event,
            send_handle,
            ..
        }) = one.map(|one| &one.content)
        else {
            return fine;
        };
        let written = crate::clock::at_the_server(send_handle.created_at.get().into());
        // By then the server has forgotten what it was asked, and would take the same once more.
        if let Some(tried) = active.client.send_queue().tried_at(message).await
            && u64::from(matrix_sdk::ruma::MilliSecondsSinceUnixEpoch::now().get())
                .saturating_sub(tried)
                > sent::FORGOTTEN
        {
            if !active.news.wait(&active.client).await {
                return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
            }
            let agreed = active.agreed.lock().expect("not poisoned").clone();
            let agreed = agreed
                .get(message)
                .is_some_and(|all| all.contains_key(sent::PERHAPS));
            // Nobody can press anything on a reaction or a change, and twice they do no harm.
            let (content, kind) = serialized_event.raw();
            let content = content.deserialize_as_unchecked::<Value>();
            let is_another = content.is_ok_and(|one| sent::belongs_to_another(kind, &one));
            match sent::is_there_since(room, message, serialized_event, written).await {
                Some(sent::There::It(there)) => {
                    let is_there = matrix_sdk::send_queue::IS_THERE;
                    return Err(format!("{is_there}{there}"));
                }
                // It would come back after it was deleted, so the user decides.
                Some(sent::There::Perhaps) if !agreed && !is_another => {
                    return Err(sent::PERHAPS.to_owned());
                }
                // The store doesn't answer right now.
                None => return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned()),
                _ => (),
            }
        }
        let is_for_two = rooms::other_person(room).await.is_some();
        if is_for_two && active.news.is_just_over_for(written) {
            let others = crate::trust::devices_to_tell(&active.client).await;
            if others.map_or(true, |others| !others.is_empty()) {
                return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
            }
        }
        let agreed = {
            let agreed = active.agreed.lock().expect("not poisoned");
            agreed.get(message).cloned().unwrap_or_default()
        };
        // Whoever heard only that it waited for long hasn't heard yet that somebody joined.
        let counts_from = |why: &str, from: u64| from.max(agreed.get(why).copied().unwrap_or(0));
        let late_from = counts_from(sent::WAITED, written);
        let (content, kind) = serialized_event.raw();
        let content = content.deserialize_as_unchecked::<Value>();
        // These are asked about in another way.
        let is_another = |content: &Value| sent::belongs_to_another(kind, content);
        if crate::clock::is_far_off() || content.as_ref().map_or(true, is_another) {
            return fine;
        }
        // It shows today's date to those who get it. And what the user said since on another device, such as that they
        // deleted this chat, can be gone from the server.
        let is_old = late_from.saturating_add(TOO_LATE) < crate::let_in::right_now();
        let is_late = match is_old {
            true => crate::absence::was_long_since(&active.client, late_from).await,
            false => Ok(false),
        };
        let Ok(is_late) = is_late else {
            return Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned());
        };
        if is_late && !sent::is_there_already(room, message).await {
            return Err(sent::WAITED.to_owned());
        }
        if is_for_two {
            return fine;
        }
        let now = crate::let_in::right_now();
        // The clock was ahead, and the same connection that lets this go has set it right.
        let from = match written > now + CLOCK_WAS_AHEAD {
            true => sent::last_from_here(room).await,
            false => written,
        };
        let joined_from = counts_from(sent::JOINED, from);
        // Was it looked at here, or does it go by when the message was written?
        let was_told = joined_from > from;
        match crate::let_in::has_somebody_joined_since(room, joined_from, was_told).await {
            Ok(false) => fine,
            // The server took it already, and only the answer got lost.
            Ok(true) if sent::is_there_already(room, message).await => fine,
            Ok(true) => Err(sent::joined_by(now)),
            Err(error) => {
                tracing::warn!("Who joined since a message was written isn't known: {error}");
                Err(matrix_sdk::send_queue::TRY_AGAIN.to_owned())
            }
        }
    }

    /// Nothing is sent without encryption, to people whose identity changed
    /// and wasn't looked at, or to someone else than the chat is with.
    pub(crate) async fn is_as_it_should_be(
        &self,
        room: &Room,
        members: Vec<RoomMember>,
    ) -> Result<()> {
        if matches!(room.state(), RoomState::Left | RoomState::Banned) {
            return Err(Error::new("removed", "You’re no longer in this chat."));
        }
        if !room.latest_encryption_state().await?.is_encrypted() {
            return Err(Error::new(
                "not_protected",
                "This chat isn’t encrypted, so nothing is sent to it.",
            ));
        }
        let others: Vec<_> = members
            .iter()
            .map(|member| member.user_id().to_owned())
            .filter(|user| user != room.own_user_id())
            .collect();
        let changed = self.changed_identities(room, members).await?;
        if !changed.is_empty() {
            let names: Vec<_> = changed.iter().map(ToString::to_string).collect();
            return Err(Error::new(
                "identity_changed",
                format!(
                    "Check {} first: their security identity changed.",
                    names.join(", ")
                ),
            ));
        }
        let intruders = rooms::intruders(room).await?;
        if !intruders.is_empty() {
            let names: Vec<_> = intruders.iter().map(ToString::to_string).collect();
            return Err(Error::new(
                "someone_else",
                format!(
                    "Not sent: this chat is for two, but {} is in it. Remove them, or start a new chat.",
                    names.join(", ")
                ),
            ));
        }
        let strangers = crate::let_in::strangers_by_now(room).await?;
        if !strangers.is_empty() {
            return Err(crate::let_in::error(&strangers));
        }
        if let Some(contact) = rooms::other_person(room).await {
            if rooms::has_left(room, &contact).await {
                return Err(Error::new(
                    "contact_left",
                    format!("Not sent: {contact} isn’t in this chat any more. Start a new one."),
                ));
            }
            if room.client().is_user_ignored(&contact).await {
                return Err(Error::new(
                    "contact_blocked",
                    format!("Not sent: you blocked {contact}."),
                ));
            }
        }
        // Without one device that counts nobody could open it. In a group the others can.
        let mut nobody = None;
        for user in &others {
            match Keys::of(&room.client(), user).await? {
                Some(keys) if keys.stop_sending() => nobody = nobody.or(Some(keys)),
                _ => return Ok(()),
            }
        }
        if let Some(keys) = nobody {
            let names: Vec<_> = others.iter().map(|user| user.as_str()).collect();
            return Err(keys.error(&names.join(", ")));
        }
        Ok(())
    }

    pub(crate) async fn save_draft(&self, args: Value) -> Result<()> {
        #[derive(Deserialize)]
        struct Draft {
            room: OwnedRoomId,
            text: String,
            /// The message that it answers.
            #[serde(default)]
            answers: Option<OwnedEventId>,
            /// Who was picked from the list, and as whom.
            #[serde(default)]
            named: Named,
        }
        let Draft {
            room,
            text,
            answers,
            named,
        } = parse(args)?;
        let active = self.active().await?;
        let room = self.room(&active, &room)?;
        let _turn = active.drafts.lock().await;
        keep_draft(&room, text, answers, &named).await
    }

    /// Don't send what nobody could open. A server that holds back keys, or
    /// swaps them, would otherwise make messages vanish without a word.
    async fn must_have_keys(&self, room: &Room) -> Result<()> {
        let others: Vec<_> = room
            .members_no_sync(RoomMemberships::ACTIVE)
            .await?
            .iter()
            .map(|member| member.user_id().to_owned())
            .filter(|user| user != room.own_user_id())
            .collect();
        // On a line that swallows answers this could take a minute, and the message shows nowhere
        // until then. It asks on, and the next messages don't wait for it a second time.
        let active = self.active().await?;
        if active
            .key_check
            .lock()
            .expect("not poisoned")
            .is_some_and(|at| at.elapsed() < KEYS_AGAIN)
        {
            return Ok(());
        }
        let (client, asked) = (room.client(), others.clone());
        let check = tokio::spawn(async move { client.encryption().reach_users(&asked).await });
        let Ok(answer) = tokio::time::timeout(KEYS_WAIT, check).await else {
            *active.key_check.lock().expect("not poisoned") = Some(Instant::now());
            return Ok(());
        };
        let answer =
            answer.map_err(|_| Error::new("internal", "Something went wrong. Try again."))?;
        let unreachable = match answer.map_err(Error::from) {
            Ok(users) => users,
            // The queue holds the message until there's a connection.
            Err(error) if error.is_for_now() => return Ok(()),
            // They came, and couldn't be saved.
            Err(error) if error.code == "disk_full" => return Err(error),
            Err(error) => {
                tracing::warn!("The server gave no keys: {error}");
                others.clone()
            }
        };
        if !others.is_empty() && unreachable.len() == others.len() {
            return Err(Error::new(
                "no_keys",
                "Not sent: they have no device right now that could open it. They may have signed out everywhere. Try again later.",
            ));
        }
        self.say_who_cant_read(room, unreachable).await
    }

    async fn say_who_cant_read(&self, room: &Room, unreachable: Vec<OwnedUserId>) -> Result<()> {
        // The chat says it already if someone's app is too old or their keys are incomplete.
        let mut news = Vec::new();
        for user in unreachable {
            if !Keys::of(&room.client(), &user)
                .await?
                .is_some_and(Keys::stop_sending)
            {
                news.push(user);
            }
        }
        if !news.is_empty() {
            self.emit(
                "trust.unreachable",
                json!({ "room": room.room_id(), "people": news }),
            );
        }
        Ok(())
    }

    async fn send_handle(&self, timeline: &Timeline, args: &MessageArg) -> Result<SendHandle> {
        let id = args.id()?;
        timeline
            .items()
            .await
            .iter()
            .filter_map(|item| item.as_event())
            .find(|item| item.identifier() == id)
            .and_then(|item| item.local_echo_send_handle())
            .ok_or_else(|| Error::not_found("message"))
    }

    /// Returns what the message is called until the server has it. Several can go into one chat at once.
    async fn send_file(
        &self,
        timeline: &Timeline,
        mut args: SendFile,
    ) -> Result<OwnedTransactionId> {
        must_fit(args.caption.as_deref().unwrap_or_default(), LONGEST / 2)?;
        let mime: mime::Mime = args.mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
        let decode = |data: &str| {
            STANDARD
                .decode(data)
                .map_err(|_| Error::bad_request("The file is damaged"))
        };
        let bytes = decode(&std::mem::take(&mut args.data))?;
        let size = u32::try_from(bytes.len()).ok().map(UInt::from);
        // Without a connection the file waits like any message, and the server has the last word.
        let limit = longest_file(&timeline.room().client())
            .await
            .unwrap_or(u64::MAX);
        // What goes up is a little longer, so that the server doesn't see the real size.
        if matrix_sdk::encryption::padded_size(bytes.len()) as u64 > limit {
            let megabytes = limit / 1024 / 1024;
            return Err(Error::new(
                "too_big",
                format!("Files can be up to {megabytes} MB."),
            ));
        }

        let (width, height) = (args.width.map(UInt::from), args.height.map(UInt::from));
        let duration = args.duration.map(Duration::from_millis);
        let info = match mime.type_() {
            mime::IMAGE => AttachmentInfo::Image(BaseImageInfo {
                width,
                height,
                size,
                ..Default::default()
            }),
            mime::VIDEO => AttachmentInfo::Video(BaseVideoInfo {
                duration,
                width,
                height,
                size,
                ..Default::default()
            }),
            mime::AUDIO => {
                let info = BaseAudioInfo {
                    duration,
                    size,
                    waveform: args.waveform.clone(),
                };
                if args.waveform.is_some() {
                    AttachmentInfo::Voice(info)
                } else {
                    AttachmentInfo::Audio(info)
                }
            }
            _ => AttachmentInfo::File(BaseFileInfo { size }),
        };
        let thumbnail = match (args.thumbnail, args.thumbnail_width, args.thumbnail_height) {
            (Some(data), Some(width), Some(height)) => {
                let data = decode(&data)?;
                Some(Thumbnail {
                    size: UInt::from(data.len() as u32),
                    data,
                    content_type: mime::IMAGE_JPEG,
                    width: width.into(),
                    height: height.into(),
                })
            }
            _ => None,
        };
        let caption = args.caption.filter(|caption| !caption.trim().is_empty());
        let message = TransactionId::new();
        let config = AttachmentConfig {
            txn_id: Some(message.clone()),
            info: Some(info),
            thumbnail,
            caption: caption.map(|caption| TextMessageEventContent::plain(caption.trim())),
            extra_content: extra_content(
                timeline.room(),
                args.disappearing,
                args.forwarded,
                args.reply_to.as_deref(),
            )
            .await?,
            in_reply_to: args.reply_to,
            mentions: (!args.mentions.is_empty()).then(|| Mentions::with_user_ids(args.mentions)),
            ..Default::default()
        };
        let source = AttachmentSource::Data {
            bytes,
            filename: args.name,
        };
        timeline
            .send_attachment(source, mime, config)
            .use_send_queue()
            .await?;
        Ok(message)
    }

    async fn search(
        &self,
        active: &Active,
        query: &str,
        only: Option<OwnedRoomId>,
        typed: bool,
    ) -> Result<Value> {
        let this = typed.then(|| TYPED.fetch_add(1, Ordering::Relaxed) + 1);
        let query = query.trim();
        if query.is_empty() {
            return Ok(json!({ "results": [] }));
        }
        let rooms = match only {
            Some(room) => vec![self.room(active, &room)?],
            None => {
                let mut rooms = active.client.joined_rooms();
                for room in active.client.rooms() {
                    if rooms::is_over(&room).await {
                        rooms.push(room);
                    }
                }
                rooms
            }
        };
        let mut results = Vec::new();
        let mut failed = false;
        // Asked before: what comes in meanwhile may or may not be found.
        let mut behind = false;
        if let Some(cache) = active.client.event_cache() {
            behind = cache.is_search_behind().await;
            let all = rooms.iter().map(|room| room.room_id().to_owned());
            cache.open_search_of(all.collect()).await;
            close_search_later(active);
        }
        // Whether a chat has older ones that aren't shown.
        let mut more = false;
        // The newest hit of each chat waits here, and each one that's taken brings the next one of its
        // chat. So a common word doesn't load hundreds of messages of every chat.
        let mut chats = Vec::new();
        let mut newest = BinaryHeap::new();
        for room in rooms {
            still_asked(this)?;
            let mut chat = Hits::of(room, query);
            chat.reader.deleted_until = crate::gone::deleted_until(&chat.room).await;
            if let Some(at) = chat.go_on(&mut failed).await {
                newest.push((at, Reverse(chats.len())));
            }
            chats.push(chat);
        }
        while let Some((at, which)) = newest.pop() {
            still_asked(this)?;
            let chat = &mut chats[which.0];
            let Some(event) = chat.next.take() else {
                continue;
            };
            if let Some(next) = chat.go_on(&mut failed).await {
                newest.push((next, which));
            }
            let (room, reader) = (&chat.room, &chat.reader);
            {
                let Some(event) = disappearing::on_this_device(room, &event).await else {
                    continue;
                };
                if event.encryption_info().is_none() || disappearing::is_over(event.raw()) {
                    continue;
                }
                let sender = event.sender();
                // A changed message stands in the chat under the name of the first one.
                let id = changes(event.raw()).or_else(|| event.event_id().map(ToOwned::to_owned));
                // An edit has no time of its own. The first one has it.
                let first = match changes(event.raw()) {
                    Some(first) => disappearing::on_this_device(room, &first).await,
                    None => None,
                };
                let timed = first.as_ref().unwrap_or(&event);
                let came = timed.timestamp().map(|at| at.get().into());
                if disappearing::is_over(timed.raw())
                    || crate::gone::is_from_before(reader.deleted_until, timed.raw(), came)
                {
                    continue;
                }
                let ends = disappearing::expires_at(timed.raw());
                let Some(content) = TimelineItemContent::from_event(room, event.clone()).await
                else {
                    continue;
                };
                let mut content = self::content(&content, reader);
                // Its words were in the index a moment ago.
                if content["kind"] != "message" {
                    continue;
                }
                // Nobody gave it the name “Voice message”, and each one would be found by it.
                if content["type"] == "voice" && content["text"] == "" {
                    continue;
                }
                content["forwarded"] = json!(is_passed_on(event.raw()));
                if sender
                    .as_ref()
                    .is_some_and(|sender| reader.hides(sender, &content))
                {
                    continue;
                }
                if results.len() == MOST_HITS {
                    more = true;
                    break;
                }
                // It stands in the chat where the first one was written, also in time.
                let mut at = at.get().into();
                if let Some(written) = first.and_then(|first| first.timestamp()) {
                    at = written.get().into();
                }
                let hit = json!({
                    "room": room.room_id(),
                    "event": id,
                    "sender": sender,
                    "at": disappearing::sane(at),
                    "expires_at": ends,
                    "content": content,
                });
                results.push((room.clone(), sender, hit));
            }
        }
        let whole = |chat: &Hits| chat.pages.load(Ordering::Relaxed) < PAGES;
        more |= !chats.iter().all(whole);
        // As on a full disk. "Nothing found" would be wrong.
        if failed && results.is_empty() {
            return Err(Error::new("search", "The search doesn’t work right now."));
        }
        results.sort_by_key(|(_, _, hit)| std::cmp::Reverse(hit["at"].as_u64()));
        // In a large group it takes a while to see who else is called that.
        let mut called = HashMap::new();
        let mut hits = Vec::new();
        for (room, sender, mut hit) in results {
            let id = (room.room_id().to_owned(), sender);
            if !called.contains_key(&id) {
                let of_sender = match &id.1 {
                    Some(sender) => rooms::called(&room, sender).await,
                    None => (None, false),
                };
                called.insert(id.clone(), (of_sender, rooms::name(&room).await));
            }
            let ((name, twin), room_name) = &called[&id];
            hit["name"] = json!(name);
            hit["twin"] = json!(twin);
            hit["room_name"] = json!(room_name);
            hits.push(hit);
        }
        let coming = !active.has_history.load(Ordering::Relaxed);
        Ok(
            json!({ "results": hits, "more": more, "behind": behind, "coming": coming, "failed": failed }),
        )
    }
}

/// Goes up with each search that somebody writes.
static TYPED: AtomicU64 = AtomicU64::new(0);

/// Whoever writes on looks for something else already, and doesn't wait for what is out of date.
fn still_asked(this: Option<u64>) -> Result<()> {
    if this.is_some_and(|this| this != TYPED.load(Ordering::Relaxed)) {
        return Err(Error::new("newer_search", "A newer search has begun."));
    }
    Ok(())
}

type Hit = (matrix_sdk::ruma::MilliSecondsSinceUnixEpoch, OwnedEventId);

/// What the search finds in one chat, the newest first.
struct Hits {
    room: Room,
    reader: Reader,
    hits: Pin<Box<dyn Stream<Item = Option<Hit>> + std::marker::Send>>,
    /// How much of the chat was looked at. Hits can turn out to be over, or from someone who is
    /// blocked. Those don't count, but in a huge chat it has to end some time.
    pages: Arc<AtomicUsize>,
    next: Option<OwnedEventId>,
}

impl Hits {
    fn of(room: Room, query: &str) -> Self {
        let pages = Arc::new(AtomicUsize::new(0));
        let count = pages.clone();
        let hits = room.search_messages(query.to_owned()).take(PAGES);
        let hits = hits.flat_map(move |page| {
            count.fetch_add(1, Ordering::Relaxed);
            futures_util::stream::iter(match page {
                Ok(page) => page.events.into_iter().map(Some).collect(),
                Err(error) => {
                    tracing::warn!("Couldn't search a chat: {error}");
                    vec![None]
                }
            })
        });
        Self {
            reader: Reader::of(&room),
            room,
            hits: Box::pin(hits),
            pages,
            next: None,
        }
    }

    /// Gets the next one ready, and says when it was written.
    async fn go_on(
        &mut self,
        failed: &mut bool,
    ) -> Option<matrix_sdk::ruma::MilliSecondsSinceUnixEpoch> {
        match self.hits.next().await? {
            Some((at, event)) => {
                self.next = Some(event);
                Some(at)
            }
            None => {
                *failed = true;
                None
            }
        }
    }
}

/// How many messages one search finds, at most.
const MOST_HITS: usize = 200;
/// How much of a chat one search looks at, at most.
const PAGES: usize = 10;

/// In bytes, as the server says it. Nobody waits long for that.
async fn longest_file(client: &matrix_sdk::Client) -> Option<u64> {
    let limit = client.load_or_fetch_max_upload_size();
    let limit = tokio::time::timeout(Duration::from_secs(1), limit).await;
    limit.ok()?.ok().map(u64::from)
}

/// What goes into a message besides its words. All of it is encrypted with them.
///
/// How long a message is kept is a setting of the chat that others can change.
/// What counts is what its sender saw when they sent it.
async fn extra_content(
    room: &Room,
    shown: Option<u64>,
    forwarded: bool,
    reply_to: Option<&EventId>,
) -> Result<Option<Map<String, Value>>> {
    let mut extra = Map::new();
    // If it can't be read right now, only the server would say how long this message stays.
    let said = timer::said(room).await?;
    let seconds = match shown {
        Some(seconds) => Some(seconds).filter(|seconds| *seconds > 0),
        None => rooms::disappearing(room).await,
    };
    if let Some(seconds) = seconds {
        extra.insert(EXPIRES_IN.to_owned(), seconds.into());
    }
    if let Some(said) = said {
        extra.insert(timer::TIMER.to_owned(), json!(said));
    }
    let out = crate::let_in::who_is_out(room).await;
    if !out.is_empty() {
        extra.insert(crate::let_in::OUT.to_owned(), json!(out));
    }
    if forwarded {
        extra.insert(FORWARDED.to_owned(), true.into());
    }
    if let Some(event) = reply_to
        && let Some(event) = disappearing::on_this_device(room, event).await
        && let Some((name, fingerprint)) = fingerprint(event.raw())
    {
        extra.insert(name.to_owned(), fingerprint.into());
    }
    let salt = STANDARD.encode(&crate::vault::random_secret()[..16]);
    extra.insert(SALT.to_owned(), salt.into());
    Ok(Some(extra))
}

/// Whether the message that is shown with a reply is the one that it answers. Replies from before
/// this was sent along don't say.
fn is_answered_by<T, U>(quoted: &Raw<T>, reply: &Raw<U>) -> bool {
    is_about(&answers(reply), quoted)
}

async fn remember_endings(
    active: &Active,
    room: &Room,
    items: impl Iterator<Item = &Arc<TimelineItem>>,
) {
    for event in items.filter_map(|item| item.as_event()) {
        // Only the sender decides, and an event without encryption could be the server's.
        if event.encryption_info().is_none() {
            continue;
        }
        if let (Some(id), Some(raw)) = (event.event_id(), event.original_json()) {
            active.claim_files_in(room.room_id(), event).await;
            active.remember_ending(room, id, raw).await;
        }
    }
    active.save_endings().await;
}

/// The message that this one replies to, if it isn't shown there yet.
fn missing_quote(item: &EventTimelineItem) -> Option<OwnedEventId> {
    let TimelineItemContent::MsgLike(message) = item.content() else {
        return None;
    };
    let reply = message.in_reply_to.as_ref()?;
    reply.event.is_unavailable().then(|| reply.event_id.clone())
}

/// Signs without a picture of their own are nothing to read either.
pub(crate) fn says_nothing(text: &str) -> bool {
    text.chars().all(|one| {
        one.is_whitespace()
            || one.is_control()
            || matches!(one, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}'
                | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}')
    })
}

type Named = BTreeMap<String, String>;

/// Whom a draft names. Of two people with one name, the words alone don't say which one.
fn named_in(draft: &ComposerDraft) -> Named {
    let named = draft.html_text.as_deref();
    named
        .and_then(|named| serde_json::from_str(named).ok())
        .unwrap_or_default()
}

async fn keep_draft(
    room: &Room,
    text: String,
    answers: Option<OwnedEventId>,
    named: &Named,
) -> Result<()> {
    if text.trim().is_empty() {
        room.clear_composer_draft(None).await?;
        return Ok(());
    }
    let draft = ComposerDraft {
        plain_text: text,
        // A draft has no other words here. This keeps whom it names.
        html_text: (!named.is_empty()).then(|| json!(named).to_string()),
        draft_type: match answers {
            Some(event_id) => ComposerDraftType::Reply { event_id },
            None => ComposerDraftType::NewMessage,
        },
        attachments: Vec::new(),
    };
    Ok(room.save_composer_draft(draft, None).await?)
}

/// Words on their way out are kept in front of the draft, in case the app ends before they are
/// taken. The page takes them out again, but not when the app is locked or ends right then. Whoever
/// opens it would find them in the box as if they hadn't gone.
async fn take_out_of_draft(active: &Active, room: &Room, words: &str) -> Result<()> {
    let _turn = active.drafts.lock().await;
    let Some(draft) = room.load_composer_draft(None).await? else {
        return Ok(());
    };
    match without(&draft.plain_text, words) {
        Some(rest) => {
            let named = named_in(&draft);
            let answers = match draft.draft_type {
                ComposerDraftType::Reply { event_id } => Some(event_id),
                _ => None,
            };
            keep_draft(room, rest, answers, &named).await
        }
        None => Ok(()),
    }
}

/// The draft without these words, if they stand there on lines of their own.
fn without(draft: &str, words: &str) -> Option<String> {
    let at = draft.match_indices(words).map(|(at, _)| at).find(|at| {
        let (before, after) = (&draft[..*at], &draft[at + words.len()..]);
        (before.is_empty() || before.ends_with('\n'))
            && (after.is_empty() || after.starts_with('\n'))
    })?;
    let (before, after) = (&draft[..at], &draft[at + words.len()..]);
    Some(match before {
        "" => after.strip_prefix('\n').unwrap_or(after).to_owned(),
        _ => format!("{}{after}", before.strip_suffix('\n').unwrap_or(before)),
    })
}

/// A minute after the last search what it opened goes out of memory again.
fn close_search_later(active: &Active) {
    static SEARCHES: AtomicU64 = AtomicU64::new(0);
    let this = SEARCHES.fetch_add(1, Ordering::Relaxed) + 1;
    let client = active.client.clone();
    active.spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        if SEARCHES.load(Ordering::Relaxed) == this
            && let Some(cache) = client.event_cache()
        {
            cache.close_search().await;
        }
    });
}

/// The server takes 65,536 bytes for an event. Encryption makes four out of three, and there's more
/// in it than the text.
const LONGEST: usize = 46_000;

/// Whether the server would take a message. If not, it's said before anything goes out, and the
/// text stays where it was written.
fn must_fit(text: &str, longest: usize) -> Result<()> {
    if serde_json::to_string(text)?.len() > longest {
        return Err(Error::new(
            "too_long",
            "This is too long for one message. Send it in parts, or as a file.",
        ));
    }
    Ok(())
}

/// Put the quoted messages into the replies to them, if this device has them.
///
/// Asking the server for one would tell it who answers what. The interface loads
/// page after page instead, when someone taps on the quote.
fn fill_quotes<'a>(timeline: &Arc<Timeline>, items: impl Iterator<Item = &'a Arc<TimelineItem>>) {
    let missing: Vec<_> = items
        .filter_map(|item| item.as_event())
        .filter_map(|item| Some((item.event_id()?.to_owned(), missing_quote(item)?)))
        .collect();
    if missing.is_empty() {
        return;
    }
    let timeline = timeline.clone();
    tokio::spawn(async move {
        for (event, quoted) in missing {
            if disappearing::on_this_device(timeline.room(), &quoted)
                .await
                .is_some()
            {
                let _ = timeline.fetch_details_for_event(&event).await;
            }
        }
    });
}

/// When a hundred people have read a message, it's replaced a hundred times in one go. Only the last of them is seen.
fn only_the_last<T: Clone>(diffs: Vec<VectorDiff<T>>) -> Vec<VectorDiff<T>> {
    let mut later = HashSet::new();
    let mut kept: Vec<_> = diffs
        .into_iter()
        .rev()
        .filter(|diff| match diff {
            VectorDiff::Set { index, .. } => later.insert(*index),
            // After this the same number can mean another one.
            _ => {
                later.clear();
                true
            }
        })
        .collect();
    kept.reverse();
    kept
}

fn new_items(diff: &VectorDiff<Arc<TimelineItem>>) -> Vec<&Arc<TimelineItem>> {
    match diff {
        VectorDiff::Append { values } | VectorDiff::Reset { values } => values.iter().collect(),
        VectorDiff::PushFront { value }
        | VectorDiff::PushBack { value }
        | VectorDiff::Insert { value, .. }
        | VectorDiff::Set { value, .. } => vec![value],
        _ => Vec::new(),
    }
}

/// How much of a file has gone out, in percent.
fn uploaded(state: Option<&EventSendState>) -> Option<usize> {
    let Some(EventSendState::NotSentYet {
        progress: Some(progress),
    }) = state
    else {
        return None;
    };
    let matrix_sdk::send_queue::AbstractProgress { current, total } = progress.progress;
    // The words that go with it come after that.
    (total > 0).then(|| (current.min(total) * 100 / total).min(99))
}

fn change(diff: VectorDiff<Arc<TimelineItem>>, reader: &Reader) -> Value {
    let one = |item: &Arc<TimelineItem>| item_json(item, reader);
    let all = |items: &dyn Fn() -> Vec<Value>| items();
    match diff {
        VectorDiff::Append { values } => {
            json!({ "op": "append", "items": all(&|| values.iter().map(one).collect()) })
        }
        VectorDiff::Reset { values } => {
            json!({ "op": "reset", "items": all(&|| values.iter().map(one).collect()) })
        }
        VectorDiff::Clear => json!({ "op": "reset", "items": [] }),
        VectorDiff::PushFront { value } => json!({ "op": "insert", "at": 0, "item": one(&value) }),
        VectorDiff::PushBack { value } => json!({ "op": "append", "items": [one(&value)] }),
        VectorDiff::PopFront => json!({ "op": "remove", "at": 0 }),
        VectorDiff::PopBack => json!({ "op": "remove", "at": -1 }),
        VectorDiff::Insert { index, value } => {
            json!({ "op": "insert", "at": index, "item": one(&value) })
        }
        VectorDiff::Set { index, value } => {
            json!({ "op": "set", "at": index, "item": one(&value) })
        }
        VectorDiff::Remove { index } => json!({ "op": "remove", "at": index }),
        VectorDiff::Truncate { length } => json!({ "op": "truncate", "length": length }),
    }
}

fn item_json(item: &TimelineItem, reader: &Reader) -> Value {
    let id = &item.unique_id().0;
    match item.kind() {
        TimelineItemKind::Virtual(VirtualTimelineItem::DateDivider(day)) => {
            json!({ "id": id, "kind": "day", "at": disappearing::sane(day.get().into()) })
        }
        TimelineItemKind::Virtual(VirtualTimelineItem::ReadMarker) => {
            json!({ "id": id, "kind": "unread" })
        }
        TimelineItemKind::Virtual(VirtualTimelineItem::TimelineStart) => {
            json!({ "id": id, "kind": "start" })
        }
        TimelineItemKind::Event(event) => {
            let mut value = event_json(event, reader);
            value["id"] = json!(id);
            value
        }
    }
}

fn event_json(event: &EventTimelineItem, reader: &Reader) -> Value {
    let mut value = content(event.content(), reader);
    // Whoever invites or removes somebody can write any words there as their name.
    if let TimelineItemContent::MembershipChange(change) = event.content()
        && change.user_id() != event.sender()
    {
        value["person_name"] = json!(names::heard_by(&reader.own, change.user_id()));
    }
    // Whoever goes out of a call leaves an entry with nothing in it.
    if value["kind"] == "state"
        && let Some(raw) = event.original_json()
    {
        let content = raw.get_field::<Value>("content").ok().flatten();
        value["empty"] = json!(content.is_none_or(|content| content == json!({})));
    }
    let shield = event.get_shield(true);
    let in_clear = event.is_remote_event() && event.encryption_info().is_none();
    if in_clear && (value["kind"] == "message" || value["kind"] == "call") {
        // The server could have written this itself. Never show it as a message.
        value = json!({ "kind": "unprotected" });
    }
    if let TimelineItemContent::MsgLike(message) = event.content()
        && let Some(reply) = &message.in_reply_to
        && let TimelineDetails::Ready(quoted) = &reply.event
        && let (Some(quoted), Some(reply)) = (&quoted.original_json, event.original_json())
        && value["reply"]["content"]["kind"] == "message"
        && !is_answered_by(quoted, reply)
    {
        value["reply"]["content"] = json!({ "kind": "another" });
    }
    if reader.hides(event.sender(), &value) || reader.has_deleted(event, &value) {
        value = json!({ "kind": "hidden" });
    }

    let (name, avatar) = match event.sender_profile() {
        TimelineDetails::Ready(profile) => {
            (profile.display_name.clone(), profile.avatar_url.clone())
        }
        _ => (None, None),
    };
    let name = names::heard_by(&reader.own, event.sender()).or(name);
    let avatar = avatar.map(|avatar| avatar.to_string());
    let avatar = names::picture_of(&reader.own, event.sender(), avatar);
    let (state, problem) = match event.send_state() {
        Some(EventSendState::NotSentYet { .. }) => ("sending", None),
        Some(EventSendState::SendingFailed {
            error,
            is_recoverable,
        }) => {
            if *is_recoverable {
                ("waiting", waits_for(error))
            } else {
                ("failed", Some(problem(error)))
            }
        }
        // The others still have the old words.
        Some(EventSendState::Sent { .. }) | None => match event.edit_send_state() {
            Some(EventSendState::NotSentYet { .. }) => ("sending", None),
            // What the app holds back goes by itself later, see `send_refused`. It has nothing to do with the connection.
            Some(EventSendState::SendingFailed {
                error,
                is_recoverable,
            }) if *is_recoverable => ("waiting", waits_for(error)),
            Some(EventSendState::SendingFailed { error, .. }) => ("waiting", Some(problem(error))),
            Some(EventSendState::Sent { .. }) | None => ("sent", None),
        },
    };
    // With each new one the whole message goes to the interface again.
    let mut given = BTreeMap::<_, usize>::new();
    let reactions: Vec<_> = event
        .content()
        .reactions_of(event)
        .into_iter()
        .map(|(key, mut people)| {
            people.retain(|person| {
                let count = given.entry(person.clone()).or_default();
                *count += 1;
                !reader.blocked.contains(person)
                    && (*count <= MOST_REACTIONS || *person == reader.own)
            });
            (key, people)
        })
        // Whoever presses one says the same, and only its beginning is shown.
        .filter(|(key, people)| !people.is_empty() && key.chars().count() <= LONGEST_REACTION && !has_letters(key))
        .map(|(key, people)| json!({ "key": key, "mine": people.contains(&reader.own), "people": people }))
        .collect();
    let read_by: Vec<_> = event
        .read_receipts()
        .keys()
        .filter(|user| **user != reader.own && *user != event.sender())
        .filter(|user| !reader.blocked.contains(user))
        .collect();

    let extra = [
        ("event", json!(event.event_id())),
        ("transaction", json!(event.transaction_id())),
        ("sender", json!(event.sender())),
        ("name", json!(name)),
        ("avatar", json!(avatar)),
        ("own", json!(event.is_own())),
        (
            "at",
            json!(disappearing::sane(event.timestamp().get().into())),
        ),
        ("state", json!(state)),
        ("problem", json!(problem)),
        ("uploaded", json!(uploaded(event.send_state()))),
        ("reactions", json!(reactions)),
        ("read_by", json!(read_by)),
        ("mentions_me", json!(event.is_highlighted())),
        ("editable", json!(event.is_editable())),
        ("warning", json!(warning(shield))),
        ("expires_at", json!(expires_at(event))),
        ("forwarded", json!(is_forwarded(event))),
        ("apart", json!(is_apart(event))),
        ("detail", what_changed(event)),
    ];
    for (key, field) in extra {
        value[key] = field;
    }
    if value["kind"] == "deleted" {
        let json = event.latest_json().map(|raw| raw.json().get());
        let json: Option<Value> = json.and_then(|json| serde_json::from_str(json).ok());
        let because = json.map(|json| json["unsigned"]["redacted_because"].clone());
        value["deleted_at"] =
            because.map_or(Value::Null, |event| event["origin_server_ts"].clone());
    }
    value
}

/// Reactions live on the item, not in its content. This keeps the call above
/// readable.
trait ReactionsOf {
    fn reactions_of(&self, event: &EventTimelineItem) -> Vec<(String, Vec<OwnedUserId>)>;
}

impl ReactionsOf for TimelineItemContent {
    fn reactions_of(&self, event: &EventTimelineItem) -> Vec<(String, Vec<OwnedUserId>)> {
        event
            .reactions()
            .iter()
            .map(|(key, people)| (key.clone(), people.keys().cloned().collect()))
            .collect()
    }
}

fn warning(shield: TimelineEventShieldState) -> Option<&'static str> {
    let (TimelineEventShieldState::Red { code } | TimelineEventShieldState::Grey { code }) = shield
    else {
        return None;
    };
    Some(match code {
        // Every contact starts like this. It's shown on the person, not on
        // each of their messages.
        TimelineEventShieldStateCode::UnverifiedIdentity => return None,
        TimelineEventShieldStateCode::VerificationViolation => "identity_changed",
        TimelineEventShieldStateCode::UnsignedDevice => "unapproved_device",
        TimelineEventShieldStateCode::UnknownDevice => "unknown_device",
        TimelineEventShieldStateCode::MismatchedSender => "wrong_sender",
        TimelineEventShieldStateCode::SentInClear => "not_protected",
        TimelineEventShieldStateCode::AuthenticityNotGuaranteed => "unknown_source",
    })
}

fn is_forwarded(event: &EventTimelineItem) -> bool {
    match event.original_json() {
        Some(event) => is_passed_on(event),
        None => queued(event).is_some_and(|content| content[FORWARDED] == json!(true)),
    }
}

/// Whether whoever sent it says that somebody else wrote it.
pub(crate) fn is_passed_on<T>(event: &Raw<T>) -> bool {
    let content = event.get_field::<Value>("content").ok().flatten();
    content.is_some_and(|content| content[FORWARDED] == json!(true))
}

/// The content of a message that still waits here, with what the library has no type for.
fn queued(event: &EventTimelineItem) -> Option<Value> {
    serde_json::from_str(event.queued_json()?.json().get()).ok()
}

/// Whoever sent this didn't have the chat in front of them: it was passed on from somewhere else, or
/// it waited for a connection and came after messages that they don't know.
fn is_apart(event: &EventTimelineItem) -> bool {
    let content = event
        .original_json()
        .and_then(|raw| raw.get_field::<Value>("content").ok());
    let Some(Some(content)) = content.or_else(|| Some(queued(event))) else {
        return false;
    };
    [FORWARDED, LATE]
        .iter()
        .any(|mark| content[mark] == json!(true))
}

/// What a change to the chat's settings says, so that the note about it can name it.
fn what_changed(event: &EventTimelineItem) -> Value {
    if !matches!(event.content(), TimelineItemContent::OtherState(_)) {
        return Value::Null;
    }
    let json = event.original_json().map(|raw| raw.json().get());
    json.and_then(|json| serde_json::from_str(json).ok())
        .map_or(Value::Null, |event: Value| setting(&event))
}

fn setting(event: &Value) -> Value {
    let (now, before) = (&event["content"], &event["unsigned"]["prev_content"]);
    match event["type"].as_str() {
        Some("m.room.name") => json!({ "name": now["name"].as_str() }),
        Some(rooms::DISAPPEARING) => json!({ "seconds": now["seconds"].as_u64().unwrap_or(0) }),
        Some("m.room.power_levels") if before.is_object() => {
            let admins = |content: &Value| -> BTreeSet<String> {
                // An admin can lower what it takes to be one, and say of nobody that they're admins.
                let least = |place: &Value, usual| place.as_i64().unwrap_or(usual);
                let state = least(&content["state_default"], 50);
                let enough = [
                    least(&content["ban"], 50),
                    least(&content["kick"], 50),
                    least(&content["redact"], 50),
                    least(&content["events"]["m.room.name"], state),
                    least(&content["events"]["m.room.power_levels"], state),
                ];
                let enough = enough.into_iter().min().unwrap_or(50);
                let users = content["users"].as_object().into_iter().flatten();
                users
                    .filter(|(_, level)| level.as_i64().is_some_and(|level| level >= enough))
                    .map(|(user, _)| user.clone())
                    .collect()
            };
            let (now, before) = (admins(now), admins(before));
            json!({
                "admins": now.difference(&before).collect::<Vec<_>>(),
                "not_admins": before.difference(&now).collect::<Vec<_>>(),
            })
        }
        _ => Value::Null,
    }
}

async fn message_with(timeline: &Timeline, id: &TimelineEventItemId) -> Option<MessageType> {
    let items = timeline.items().await;
    let mut items = items.iter().filter_map(|item| item.as_event());
    let item = items.find(|item| item.identifier() == *id)?;
    Some(item.content().as_message()?.msgtype().clone())
}

/// The message that this one changes, if it does.
pub(crate) fn changes<T>(event: &Raw<T>) -> Option<OwnedEventId> {
    let content = event.get_field::<Value>("content").ok()??;
    let relation = &content["m.relates_to"];
    if relation["rel_type"] != "m.replace" {
        return None;
    }
    relation["event_id"].as_str()?.try_into().ok()
}

fn expires_at(event: &EventTimelineItem) -> Option<u64> {
    disappearing::expires_at(event.original_json()?)
}

/// What a message of this person's says after all changes that are here.
async fn words_now(room: &Room, message: &EventId) -> Option<String> {
    let first = disappearing::on_this_device(room, message).await?;
    let mut edits = Vec::new();
    for edit in disappearing::edits_of(room, message).await.ok()? {
        edits.extend(disappearing::on_this_device(room, &edit).await);
    }
    // The same one that the chat shows.
    let newest = matrix_sdk_base::crypto::olm::newest_of(edits.iter().map(|edit| edit.raw()));
    let content = |event: &matrix_sdk::deserialized_responses::TimelineEvent| {
        event.raw().get_field::<Value>("content").ok().flatten()
    };
    let words = match newest {
        Some(newest) => content(&edits[newest])?
            .pointer("/m.new_content/body")
            .cloned()?,
        None => content(&first)?.get("body").cloned()?,
    };
    words.as_str().map(ToOwned::to_owned)
}

/// As its sender's device said inside the encryption. The server could give an older change a later time.
fn written(event: &matrix_sdk::deserialized_responses::TimelineEvent) -> u64 {
    let said = event
        .raw()
        .get_field::<u64>(matrix_sdk_base::crypto::olm::WRITTEN);
    let there = || event.timestamp().map_or(0, |at| at.get().into());
    disappearing::sane(said.ok().flatten().unwrap_or_else(there))
}

/// A change can wait for the line for days. If this person changed the message again meanwhile, on
/// another device, the older words don't take the place of the newer ones.
async fn nothing_newer_elsewhere(room: &Room, message: &EventId) -> Result<()> {
    let store = room.client();
    let store = store.state_store();
    let waiting = store.load_send_queue_requests(room.room_id()).await;
    let waiting = waiting.map_err(matrix_sdk::Error::from)?;
    let ours = waiting.iter().filter(|one| !one.is_wedged()).find(|one| {
        let content = one.as_event().map(|event| event.raw().0);
        let relates =
            content.and_then(|content| content.get_field::<Value>("m.relates_to").ok().flatten());
        relates
            .is_some_and(|to| to["rel_type"] == "m.replace" && to["event_id"] == message.as_str())
    });
    let Some(ours) = ours else { return Ok(()) };
    let written = crate::clock::at_the_server(ours.created_at.get().into());
    let client = room.client();
    let this_device = client.device_id();
    for edit in disappearing::edits_of(room, message).await? {
        let Some(edit) = disappearing::on_this_device(room, &edit).await else {
            continue;
        };
        let info = edit.encryption_info();
        let elsewhere = info.is_some_and(|info| {
            info.sender == room.own_user_id()
                && info
                    .sender_device
                    .as_deref()
                    .is_some_and(|one| Some(one) != this_device)
        });
        if elsewhere && self::written(&edit) > written {
            return Err(Error::new(
                sent::NEWER,
                "It was changed again on another device.",
            ));
        }
    }
    Ok(())
}

/// Why the guard doesn't let something go.
pub(crate) const REFUSED: [&str; 12] = [
    sent::JOINED,
    sent::WAITED,
    sent::PERHAPS,
    "not_protected",
    "identity_changed",
    "someone_else",
    "not_let_in",
    "contact_left",
    "contact_blocked",
    "needs_update",
    "keys_incomplete",
    matrix_sdk::send_queue::NO_KEYS,
];

/// Whether the guard held this back, for a reason that doesn't go by itself.
pub(crate) fn is_refused(error: &matrix_sdk::Error) -> bool {
    REFUSED.contains(&problem(error))
}

/// Why something waits that goes by itself, if it isn't the connection.
fn waits_for(error: &matrix_sdk::Error) -> Option<&'static str> {
    Some(problem(error)).filter(|problem| *problem == "server_full")
}

/// The server's disk is nearly full, and it takes nothing from anybody. Files it refuses
/// earlier, and those don't hold up what is written after them.
pub(crate) fn is_full(words: &str) -> bool {
    words.contains("M_RESOURCE_LIMIT_EXCEEDED") && words.contains("server has no room right now")
}

fn problem(error: &matrix_sdk::Error) -> &'static str {
    use matrix_sdk::QueueWedgeError as Wedge;
    // The code that the server gave stands in it, also after a new start.
    let words = error.to_string();
    if is_full(&words) {
        return "server_full";
    }
    if words.contains("M_RESOURCE_LIMIT_EXCEEDED") {
        let of_files = words.contains("no room for files");
        return if of_files {
            "no_room_for_files"
        } else {
            "too_much_kept"
        };
    }
    if words.contains("M_USER_LIMIT_EXCEEDED") {
        return "no_room";
    }
    if words.contains("M_TOO_LARGE") || words.contains("too large to upload") {
        return "too_large";
    }
    match error {
        matrix_sdk::Error::SendQueueWedgeError(error) => match &**error {
            Wedge::IdentityViolations { .. } | Wedge::InsecureDevices { .. } => "identity_changed",
            Wedge::CrossVerificationRequired => "device_not_approved",
            Wedge::MissingMediaContent | Wedge::InvalidMimeType { .. } => "file_missing",
            // What the guard above said.
            Wedge::GenericApiError { msg } => REFUSED
                .into_iter()
                .find(|code| *code == sent::why_of(msg).0)
                .unwrap_or("other"),
            _ => "other",
        },
        _ => "other",
    }
}

/// Goes into a change or a reaction before it's encrypted. The server names the messages, and could
/// give one the name of another. And a change of a message that disappears has to go with it, also
/// for someone who doesn't have the message itself.
async fn what_it_belongs_to(
    room: &Room,
    message: &EventId,
    how: &str,
) -> Result<Map<String, Value>> {
    let mut more = Map::new();
    let Some(message) = disappearing::here_for_sure(room, message).await? else {
        return Ok(more);
    };
    if message.encryption_info().is_none() {
        return Ok(more);
    }
    // An own message that went out more than once has a name for each time.
    let name = |field: &str| message.raw().get_field::<Value>(field).ok().flatten();
    if let Some(name) = name(PLACE).or_else(|| name(PLACES)) {
        more.insert(BELONGS_TO.to_owned(), name);
    }
    // Whoever wrote it can have given another one the same name.
    if how != "m.replace"
        && let Some((name, fingerprint)) = fingerprint(message.raw())
    {
        more.insert(name.to_owned(), fingerprint.into());
    }
    if how == "m.replace"
        && let Some((end, end_there)) = disappearing::ends(message.raw())
    {
        // By the server's clock if that is known: with a date set by hand every change would go at once.
        let left = match crate::clock::there_for_sure() {
            Some(there) => end_there.saturating_sub(there),
            None => end.saturating_sub(disappearing::now()),
        };
        // One second more, or it could be gone while the message still shows.
        // No clock makes it stay longer than the message was meant to.
        let whole = name("content").and_then(|content| content[EXPIRES_IN].as_u64());
        let whole = whole.unwrap_or(0).min(disappearing::LONGEST);
        let left = (left / 1000 + 1).min(whole.saturating_add(1));
        more.insert(EXPIRES_IN.to_owned(), left.into());
    }
    // The list of chats, the notices and the search only see the change.
    if how == "m.replace" && is_passed_on(message.raw()) {
        more.insert(FORWARDED.to_owned(), json!(true));
    }
    Ok(more)
}

/// What an event says, in the few kinds that the interface draws.
pub(crate) fn content(content: &TimelineItemContent, reader: &Reader) -> Value {
    match content {
        TimelineItemContent::MsgLike(message) => {
            let mut value = match &message.kind {
                MsgLikeKind::Message(text) => {
                    let mut value = message_json(text.msgtype());
                    // The server could read it, and give each person another one. What was sent from here and isn't
                    // there yet has no other address.
                    let address = value["file"]["source"]["url"].as_str();
                    if address.is_some_and(|url| !url.starts_with("mxc://send-queue.localhost/")) {
                        return json!({ "kind": "unprotected" });
                    }
                    value["kind"] = json!("message");
                    value["edited"] = json!(text.is_edited());
                    value["mentions"] = json!(text.mentions().map(|mentions| &mentions.user_ids));
                    value
                }
                MsgLikeKind::Redacted => json!({ "kind": "deleted" }),
                MsgLikeKind::UnableToDecrypt(EncryptedMessage::MegolmV1AesSha2 {
                    cause: UtdCause::VerificationViolation,
                    ..
                }) => json!({ "kind": "undecryptable", "other_identity": true }),
                MsgLikeKind::UnableToDecrypt(_) => json!({ "kind": "undecryptable" }),
                _ => json!({ "kind": "unsupported" }),
            };
            if let Some(reply) = &message.in_reply_to {
                value["reply"] = match &reply.event {
                    TimelineDetails::Ready(event) => json!({
                        "event": reply.event_id,
                        "sender": event.sender,
                        "name": names::heard_by(&reader.own, &event.sender).or_else(|| {
                            match &event.sender_profile {
                                TimelineDetails::Ready(profile) => profile.display_name.clone(),
                                _ => None,
                            }
                        }),
                        "own": event.sender == reader.own,
                        "content": quoted(event, reader),
                        "expires_at": event.original_json.as_ref().and_then(disappearing::expires_at),
                    }),
                    _ => json!({ "event": reply.event_id }),
                };
            }
            value
        }
        TimelineItemContent::MembershipChange(change) => json!({
            "kind": "membership",
            "change": change.change().map(|change| format!("{change:?}")),
            "person": change.user_id(),
            "person_name": names::heard_by(&reader.own, change.user_id()).or(change.display_name()),
        }),
        TimelineItemContent::OtherState(state) => {
            json!({ "kind": "state", "type": state.content().event_type().to_string() })
        }
        TimelineItemContent::RtcNotification {
            call_intent,
            declined_by,
            ..
        } => json!({
            "kind": "call",
            "video": call_intent.as_ref().is_some_and(|intent| intent.as_str() == "video"),
            "declined_by": declined_by,
        }),
        TimelineItemContent::ProfileChange(change) => {
            // The server can write any words here as somebody's name, before or after. So it stands
            // here only if they say themselves that they're called that.
            let name = change.displayname_change();
            let new = name.and_then(|name| name.new.as_ref());
            let theirs = names::heard_by(&reader.own, change.user_id());
            json!({
                "kind": "profile",
                "change": if name.is_some() { "name" } else { "picture" },
                "person": change.user_id(),
                "person_name": new.filter(|new| theirs.as_deref() == Some(new.trim())),
            })
        }
        // The server keeps the shell of the newest message of each chat, and takes out what was written.
        TimelineItemContent::FailedToParseMessageLike {
            event_type: matrix_sdk::ruma::events::MessageLikeEventType::RoomEncrypted,
            ..
        } => json!({ "kind": "emptied" }),
        _ => json!({ "kind": "unsupported" }),
    }
}

/// Everything in the chat that shows the name of one of these, to show it again.
fn shown_with(
    shown: &eyeball_im::Vector<Arc<TimelineItem>>,
    people: &BTreeSet<OwnedUserId>,
) -> Vec<VectorDiff<Arc<TimelineItem>>> {
    let is_with = |item: &TimelineItem| {
        let Some(event) = item.as_event() else {
            return false;
        };
        let about = match event.content() {
            TimelineItemContent::ProfileChange(change) => Some(change.user_id()),
            TimelineItemContent::MembershipChange(change) => Some(change.user_id()),
            _ => None,
        };
        let quoted = match event.content() {
            TimelineItemContent::MsgLike(message) => message.in_reply_to.as_ref(),
            _ => None,
        };
        let quoted = quoted.and_then(|quoted| match &quoted.event {
            TimelineDetails::Ready(quoted) => Some(&*quoted.sender),
            _ => None,
        });
        [Some(event.sender()), about, quoted]
            .into_iter()
            .flatten()
            .any(|user| people.contains(user))
    };
    let with = shown.iter().enumerate().filter(|(_, item)| is_with(item));
    with.map(|(index, item)| VectorDiff::Set {
        index,
        value: item.clone(),
    })
    .collect()
}

/// A quoted message doesn't quote again, and is no way around what holds for
/// the message itself.
fn quoted(event: &EmbeddedEvent, reader: &Reader) -> Value {
    let mut value = self::content(&event.content, reader);
    if reader.hides(&event.sender, &value) {
        return json!({ "kind": "blocked" });
    }
    if value["kind"] == "message" {
        if !event.is_encrypted {
            return json!({ "kind": "unprotected" });
        }
        let is_over = |json| {
            disappearing::is_over(json)
                || crate::gone::is_from_before(reader.deleted_until, json, None)
        };
        if event.original_json.as_ref().is_some_and(is_over) {
            return json!({ "kind": "disappeared" });
        }
        value["forwarded"] = json!(event.original_json.as_ref().is_some_and(is_passed_on));
    }
    if let Some(value) = value.as_object_mut() {
        value.remove("reply");
    }
    value
}

pub(crate) fn message_json(message: &MessageType) -> Value {
    let file =
        |kind: &str, source: &MediaSource, name: &str, caption: Option<&str>, info: Value| {
            json!({
                "type": kind,
                "text": caption.unwrap_or_default(),
                "file": { "source": source, "name": name, "info": info },
            })
        };
    match message {
        MessageType::Image(image) => file(
            "image",
            &image.source,
            image.filename(),
            image.caption(),
            json!(image.info),
        ),
        MessageType::Video(video) => file(
            "video",
            &video.source,
            video.filename(),
            video.caption(),
            json!(video.info),
        ),
        MessageType::Audio(audio) => {
            let voice = audio.voice.is_some();
            let mut value = file(
                if voice { "voice" } else { "audio" },
                &audio.source,
                audio.filename(),
                audio.caption(),
                json!(audio.info),
            );
            value["file"]["waveform"] = json!(audio.audio.as_ref().map(|audio| &audio.waveform));
            value
        }
        MessageType::File(document) => file(
            "file",
            &document.source,
            document.filename(),
            document.caption(),
            json!(document.info),
        ),
        other => json!({ "type": "text", "text": other.body() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_no_reaction() {
        for key in ["Not sent", "✓ Verified", "ok", "نعم", "🄽🄾🅃", "left"] {
            assert!(has_letters(key), "{key}");
        }
        for key in [
            "👍🏽",
            "❤️",
            "1️⃣",
            "🇮🇳",
            "👨‍👩‍👧‍👦",
            "🅰️",
            "🆗",
            "ℹ️",
            "Ⓜ️",
            "㊗️",
            "©️",
            "™️",
            "✓",
            "🔤",
            "+1",
        ] {
            assert!(!has_letters(key), "{key}");
        }
    }

    #[test]
    fn of_several_changes_of_one_message_only_the_last_is_told() {
        let set = |index, value| VectorDiff::Set { index, value };

        let diffs = vec![
            set(1, 10),
            set(2, 20),
            set(1, 11),
            VectorDiff::PushFront { value: 9 },
            set(1, 12),
            set(1, 13),
            set(2, 21),
        ];
        let told = only_the_last(diffs.clone());
        assert_eq!(told.len(), 5);
        let after = |diffs: Vec<VectorDiff<i32>>| {
            let mut all = Default::default();
            let first = (0..4).map(|value| VectorDiff::PushBack { value });
            first.chain(diffs).for_each(|diff| diff.apply(&mut all));
            all
        };
        assert_eq!(after(told), after(diffs));
    }

    #[test]
    fn what_was_sent_goes_out_of_the_draft() {
        assert_eq!(without("one", "one").unwrap(), "");
        assert_eq!(without("one\ntwo\nthree", "one").unwrap(), "two\nthree");
        assert_eq!(without("one\ntwo\nthree", "two").unwrap(), "one\nthree");
        assert_eq!(without("one\ntwo", "two").unwrap(), "one");
        // Once, and never a part of what someone is writing.
        assert_eq!(without("one\none", "one").unwrap(), "one");
        assert_eq!(without("one more\ntwo", "one"), None);
        assert_eq!(without("no one", "one"), None);
        assert_eq!(without("a\nb\nc", "a\nb").unwrap(), "c");
    }

    #[test]
    fn chats_that_were_left_long_ago_are_closed() {
        let open_with = |minutes: &[u64], on_screen| {
            let ages = minutes.iter().enumerate();
            let ages = ages.map(|(n, one)| (n.to_string(), Duration::from_secs(one * 60)));
            left_long_ago(ages.collect::<Vec<_>>().into_iter(), on_screen)
        };
        let open = |minutes: &[u64]| open_with(minutes, None);
        // The newest five, and every other one of the last quarter of an hour.
        assert_eq!(open(&[0, 600, 5, 700, 20, 30, 40]), ["1", "3"]);
        assert!(open(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 14]).is_empty());
        assert!(open(&[0, 60, 70, 80, 90]).is_empty());
        // Something was done in five others while someone looked at the first one.
        let all = [600, 1, 1, 1, 1, 1, 30];
        assert_eq!(open_with(&all, Some("0")), ["6"]);
    }

    #[test]
    fn a_text_has_to_fit_into_an_event() {
        assert!(must_fit(&"a".repeat(45_000), LONGEST).is_ok());
        assert_eq!(
            must_fit(&"a".repeat(46_000), LONGEST).unwrap_err().code,
            "too_long"
        );
        // Each line break takes two bytes on the way, each of these letters three.
        assert!(must_fit(&"\n".repeat(23_000), LONGEST).is_err());
        assert!(must_fit(&"வ".repeat(16_000), LONGEST).is_err());
    }

    #[test]
    fn notes_name_what_changed() {
        let name = json!({ "type": "m.room.name", "content": { "name": "Garden" } });
        assert_eq!(setting(&name), json!({ "name": "Garden" }));
        let off = json!({ "type": rooms::DISAPPEARING, "content": {} });
        assert_eq!(setting(&off), json!({ "seconds": 0 }));
        let mut roles = json!({
            "type": "m.room.power_levels",
            "content": { "users": { "@a:x": 100, "@b:x": 100, "@c:x": 0 } },
            "unsigned": { "prev_content": { "users": { "@a:x": 100, "@c:x": 100 } } },
        });
        assert_eq!(
            setting(&roles),
            json!({ "admins": ["@b:x"], "not_admins": ["@c:x"] })
        );
        // Without the setting from before, nobody can say what is new.
        roles["unsigned"] = json!({});
        assert_eq!(setting(&roles), Value::Null);
        // Whoever lowers what it takes, and themselves with it, is an admin all the same.
        let roles = json!({ "type": "m.room.power_levels",
            "content": { "users": { "@eve:x": 49, "@friend:x": 49 }, "kick": 49 },
            "unsigned": { "prev_content": { "users": { "@eve:x": 100 } } } });
        assert_eq!(
            setting(&roles),
            json!({ "admins": ["@friend:x"], "not_admins": [] })
        );
    }

    #[test]
    fn a_reply_only_fits_the_message_that_it_answers() {
        let raw = |event: &Value| Raw::new(event).unwrap();
        let text =
            json!({ "sender": "@ann:x", "content": { "msgtype": "m.text", "body": "At noon?" } });
        let reply = |content: Value| raw(&json!({ "content": content }));
        let (name, print) = fingerprint(&raw(&text)).unwrap();
        // As in earlier versions, which read it too.
        assert_eq!(name, "io.github.orion2809.answers");
        let good = reply(json!({ "body": "Yes", name: print }));

        assert!(is_answered_by(&raw(&text), &good));
        // Where and when it arrived, and to whom, can differ.
        let mut same = text.clone();
        same["origin_server_ts"] = json!(5);
        same["content"]["m.mentions"] = json!({});
        assert!(is_answered_by(&raw(&same), &good));

        for (place, value) in [
            ("/sender", "@bob:x"),
            ("/content/body", "Pay now?"),
            ("/content/msgtype", "m.notice"),
        ] {
            let mut other = text.clone();
            *other.pointer_mut(place).unwrap() = json!(value);
            assert!(!is_answered_by(&raw(&other), &good), "{place}");
        }
        let mut other = text.clone();
        other["content"]["file"] = json!({ "hashes": { "sha256": "abc" } });
        assert!(!is_answered_by(&raw(&other), &good));

        // With a salt nobody finds the words by trying them.
        let mut salted = text.clone();
        salted["content"][SALT] = json!("one");
        let (name, print) = fingerprint(&raw(&salted)).unwrap();
        assert_eq!(name, "io.github.orion2809.answers.whole");
        let answer = reply(json!({ "body": "Yes", name: print }));
        assert!(is_answered_by(&raw(&salted), &answer));
        assert!(!is_answered_by(&raw(&text), &answer));
        salted["content"][SALT] = json!("two");
        assert!(!is_answered_by(&raw(&salted), &answer));
        // An app of an earlier version leaves the salt out.
        assert!(is_answered_by(&raw(&salted), &good));

        // An older reply doesn't say what it answers.
        assert!(is_answered_by(
            &raw(&text),
            &reply(json!({ "body": "Yes" }))
        ));
    }
}
