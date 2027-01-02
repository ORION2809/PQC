//! Keeps the pictures, voice messages and files of a chat on the device.
//!
//! The server deletes them after a while, so whatever isn't here by then is gone.
//! They are fetched when their message arrives. Very large ones, and more than
//! enough in one day, wait until someone opens them: otherwise anyone in a chat
//! could fill the device. The interface says so next to them.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use matrix_sdk::{
    BoxFuture, Client, Room, SharedObservable, TransmissionProgress,
    config::RequestConfig,
    deserialized_responses::TimelineEvent,
    media::{
        DefaultMediaFetcher, MediaFetcher, MediaFormat, MediaRequestParameters,
        MediaRetentionPolicy,
    },
    ruma::{
        EventId, OwnedEventId, OwnedMxcUri, OwnedRoomId, OwnedUserId, RoomId, UserId,
        events::room::{
            MediaSource,
            message::{
                MessageType, OriginalSyncRoomMessageEvent, Relation, RoomMessageEventContent,
            },
        },
    },
};
use matrix_sdk_ui::{sync_service::State, timeline::EventTimelineItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Notify, Semaphore},
};

use crate::{Active, Engine, Error, Result, disappearing::now, rooms::place_of};

/// How long a file may take without a single new byte. A whole file has no limit, since nobody
/// knows how big it is or how slow the line. But a connection can die without a word, and then a
/// picture was never there until the app started again.
const SILENCE: Duration = Duration::from_secs(45);
/// When a file didn't get here by itself, it's asked for again after these many seconds.
const AGAIN: [u64; 4] = [0, 20, 120, 900];
/// What is on its way is written no more often than that.
const WRITTEN_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct Fetcher;

impl MediaFetcher for Fetcher {
    fn fetch_media_content<'a>(
        &'a self,
        client: &'a Client,
        request: &'a MediaRequestParameters,
        progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> BoxFuture<'a, Result<Vec<u8>, matrix_sdk::Error>> {
        let config = client.request_config().timeout(Some(Duration::MAX));
        self.fetch_media_content_with_config(client, request, config, progress)
    }

    fn fetch_media_content_with_config<'a>(
        &'a self,
        client: &'a Client,
        request: &'a MediaRequestParameters,
        config: RequestConfig,
        progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> BoxFuture<'a, Result<Vec<u8>, matrix_sdk::Error>> {
        Box::pin(async move {
            let progress = progress.unwrap_or_default();
            let mut news = progress.subscribe();
            let get = DefaultMediaFetcher.fetch_media_content_with_config(
                client,
                request,
                config,
                Some(progress),
            );
            tokio::pin!(get);
            loop {
                tokio::select! {
                    file = &mut get => return file,
                    more = tokio::time::timeout(SILENCE, news.next()) => match more {
                        Ok(Some(_)) => (),
                        // Everything is here and only has to be opened.
                        Ok(None) => return get.await,
                        // The interface hears "offline", and asks again later.
                        Err(_) => return Err(matrix_sdk::Error::ConcurrentRequestFailed),
                    },
                }
            }
        })
    }
}

const WAITING: &[u8] = b"nacre.files.waiting";
const FETCHED: &[u8] = b"nacre.files.fetched";
/// Messages that are gone, while a file of theirs couldn't be removed.
const STILL_HERE: &[u8] = b"nacre.files.still_here";
/// Followed by the message, see `Whose::key`: which files it names.
const OF_MESSAGE: &str = "nacre.files.of.";
/// Followed by the file: the message that it came with.
const CAME_WITH: &str = "nacre.files.came_with.";
const MB: u64 = 1024 * 1024;
const DAY: u64 = 24 * 60 * 60 * 1000;
const PHONE: bool = cfg!(any(target_os = "android", target_os = "ios"));
/// Nothing larger is taken in, also when someone asks for it: it has to fit in memory.
const LARGEST: u64 = if PHONE { 200 * MB } else { 500 * MB };
/// Pictures of people and chats are small and have no message that says how large.
const LARGEST_PICTURE: u64 = 5 * MB;
/// The small picture that stands for a photo or a video, whatever its message says.
const LARGEST_SMALL: u64 = 2 * MB;
/// A description of an encrypted file has about 400 letters. Whoever sends a longer one gets no space for it in
/// the list of those that are still to come.
const LONGEST_SOURCE: usize = 2000;
/// So many files from one person wait at most. The older ones only come when somebody opens them, and the app
/// doesn't say so beforehand.
const MOST_WAIT: usize = 1000;
/// After so many tries a file waits for someone who opens it.
const TRIES: u8 = 3;

/// What is fetched without being asked for.
struct Limits {
    file: u64,
    day: u64,
}

static LIMITS: LazyLock<Limits> = LazyLock::new(|| {
    #[cfg(debug_assertions)]
    if let Ok(both) = std::env::var("NACRE_TEST_FILES")
        && let Some((file, day)) = both.split_once(',')
        && let (Ok(file), Ok(day)) = (file.parse(), day.parse())
    {
        return Limits { file, day };
    }
    if PHONE {
        Limits {
            file: 25 * MB,
            day: 250 * MB,
        }
    } else {
        Limits {
            file: 100 * MB,
            day: 2048 * MB,
        }
    }
});

/// A file that isn't on this device yet.
#[derive(Clone, Serialize, Deserialize)]
struct Waiting {
    source: MediaSource,
    /// What its message says.
    size: Option<u64>,
    /// Only when someone asks for it, or on another day.
    later: bool,
    tries: u8,
    /// The disk was full the last time. That's nothing against the file.
    #[serde(default)]
    no_space: bool,
    #[serde(default)]
    small: bool,
    /// Who sent it, unless it was this user.
    #[serde(default)]
    from: Option<OwnedUserId>,
    /// Since when it's in the list.
    #[serde(default = "now")]
    since: u64,
    /// The server doesn't have it any more. It stays in the list, so that its message says so.
    #[serde(default)]
    gone: bool,
}

/// Two messages say how large the same file is. Returns the second one if that counts: no file comes by itself that
/// is over the limit, and what is larger than it was said to be stops on its way.
/// One that isn't said can be as large as it may.
fn the_likely_one(first: Option<u64>, second: Option<u64>) -> Option<Option<u64>> {
    let [one, other] = [first, second].map(|size| size.unwrap_or(LIMITS.file));
    let counts = other <= LIMITS.file && (one > LIMITS.file || other > one);
    counts.then_some(second)
}

impl Waiting {
    /// Only what the file itself is to blame for counts as a try.
    fn failed(&mut self, error: &Error) {
        self.no_space = error.code == "disk_full";
        self.tries += u8::from(!self.no_space && !error.is_for_now());
    }

    /// Whether it doesn't come by itself now.
    fn is_too_much(&self, today: &Fetched) -> bool {
        self.tries >= TRIES
            || self.size.is_some_and(|size| size > LIMITS.file)
            || today.is_full(self.from.as_deref(), self.size.unwrap_or(0))
    }
}

/// How long it has been waiting for room on the disk.
struct NoSpace {
    pause: Duration,
    files: usize,
}

impl Default for NoSpace {
    fn default() -> Self {
        Self {
            pause: Duration::from_secs(15),
            files: 0,
        }
    }
}

/// Whether so much fits on the disk. No system says it in the same way, so it's tried.
async fn has_space(dir: &std::path::Path, size: u64) -> bool {
    let test = dir.join("space.tmp");
    let write = async {
        let mut file = tokio::fs::File::create(&test).await?;
        let some = vec![1; 1 << 20];
        for _ in 0..=size >> 20 {
            file.write_all(&some).await?;
        }
        file.sync_all().await
    };
    let fits = write.await.is_ok();
    let _ = tokio::fs::remove_file(&test).await;
    fits
}

/// A message. Two chats can have one with the same ID, if the server wants it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
enum Whose {
    In(OwnedRoomId, OwnedEventId),
    /// As earlier versions wrote it down.
    Somewhere(OwnedEventId),
}

impl Whose {
    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::In(..), Self::In(..)) => self == other,
            _ => self.event() == other.event(),
        }
    }

    fn event(&self) -> &EventId {
        match self {
            Self::In(_, event) | Self::Somewhere(event) => event,
        }
    }

    fn key(&self) -> String {
        match self {
            Self::In(room, event) => format!("{OF_MESSAGE}{}", place_of(room, event)),
            Self::Somewhere(event) => format!("{OF_MESSAGE}{event}"),
        }
    }
}

/// Everyone in a chat knows where its files are and can name them again in a message of their own.
/// So a file belongs to the first message that named it. If that one goes, it stays only as long as somebody
/// else's message names it too.
#[derive(Serialize, Deserialize)]
struct CameWith {
    message: Whose,
    /// When the server got the message.
    at: u64,
    /// Who wrote it, if that was remembered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<OwnedUserId>,
    /// The first ones of others that name it. Which one was first is the server's word, so if that one goes, the
    /// file stays with these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    also: Vec<CameWith>,
}

/// Of so many others.
const MOST_ALSO: usize = 8;

impl CameWith {
    /// One more message names the file. Says whether that changes anything.
    fn hear(&mut self, other: Self) -> bool {
        if self.by.is_none() || self.by == other.by {
            // Older messages can arrive later.
            let is_first = other.at < self.at;
            if is_first {
                (self.message, self.at, self.by) = (other.message, other.at, other.by);
            }
            return is_first;
        }
        let is_new = self.also.len() < MOST_ALSO && self.also.iter().all(|one| one.by != other.by);
        if is_new {
            self.also.push(other);
        }
        is_new
    }

    /// Says whether an earlier version wrote this message down without its chat.
    fn put_in_its_chat(&mut self, message: &Whose) -> bool {
        let mut changed = self.message != *message && self.message.is(message);
        if changed {
            self.message = message.clone();
        }
        for one in &mut self.also {
            changed |= one.put_in_its_chat(message);
        }
        changed
    }

    /// This message goes. What is left of it if another one still names the file, or if it's a later one of the
    /// same person: then the file stays as it is.
    fn without(mut self, message: &Whose) -> Option<Self> {
        self.also.retain(|one| !one.message.is(message));
        if !self.message.is(message) {
            return Some(self);
        }
        let mut also = std::mem::take(&mut self.also).into_iter();
        let next = also.next()?;
        Some(Self {
            also: also.collect(),
            ..next
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum OfMessage {
    Files(Vec<MediaSource>),
    /// From before it was remembered which file came with which message.
    Addresses(Vec<OwnedMxcUri>),
}

/// What came on one day without being asked for, also of files that couldn't be opened.
#[derive(Default, Serialize, Deserialize)]
struct Fetched {
    day: u64,
    bytes: u64,
    #[serde(default)]
    from: BTreeMap<OwnedUserId, u64>,
}

impl Fetched {
    /// Is there no room for this much more? One person's files take half at most of what those of the others leave of a
    /// day, so that some still come, also if two or three send without an end.
    fn is_full(&self, from: Option<&UserId>, more: u64) -> bool {
        let theirs = from.and_then(|from| self.from.get(from)).copied();
        let theirs = theirs.unwrap_or(0);
        let left = LIMITS.day.saturating_sub(self.bytes.saturating_sub(theirs));
        self.bytes.saturating_add(more) > LIMITS.day
            || from.is_some() && theirs.saturating_add(more) > left / 2
    }

    fn add(&mut self, from: Option<OwnedUserId>, more: u64) {
        self.bytes = self.bytes.saturating_add(more);
        if let Some(from) = from {
            let theirs = self.from.entry(from).or_default();
            *theirs = theirs.saturating_add(more);
        }
    }
}

pub(crate) struct Files {
    waiting: Mutex<Option<Vec<Waiting>>>,
    /// When that was written the last time, and whether something of it isn't written yet. With a thousand
    /// photos on their way it's half a megabyte, and each of them changes it three times.
    written: std::sync::Mutex<Option<Instant>>,
    unwritten: AtomicBool,
    to_write: Arc<Notify>,
    /// The page doesn't know yet which files don't come by themselves.
    to_say: Arc<Notify>,
    fetched: Mutex<()>,
    owners: Mutex<()>,
    /// Like STILL_HERE, for when not even that could be saved.
    still_here: std::sync::Mutex<BTreeSet<Whose>>,
    turns: Semaphore,
    /// What is on its way right now, so that whoever wants it too waits for that one.
    on_its_way: std::sync::Mutex<BTreeMap<String, Weak<Turn>>>,
}

/// One file on its way, and those who wait for it.
#[derive(Default)]
struct Turn {
    line: Mutex<()>,
    stop: Notify,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            waiting: Default::default(),
            written: Default::default(),
            unwritten: Default::default(),
            to_write: Default::default(),
            to_say: Default::default(),
            fetched: Default::default(),
            owners: Default::default(),
            still_here: Default::default(),
            turns: Semaphore::new(2),
            on_its_way: Default::default(),
        }
    }
}

/// Whoever sends more and more files loses their own first ones from the list, and nobody else's.
fn drop_oldest(all: &mut Vec<Waiting>, from: Option<&UserId>) {
    let is_theirs = |one: &Waiting| one.from.as_deref() == from;
    let mut too_many = all
        .iter()
        .filter(|one| is_theirs(one))
        .count()
        .saturating_sub(MOST_WAIT);
    all.retain(|one| {
        let goes = too_many > 0 && is_theirs(one);
        too_many -= usize::from(goes);
        !goes
    });
}

/// A file that a message names.
struct Named {
    source: MediaSource,
    size: Option<u64>,
    small: bool,
}

/// Faces and pictures of groups aren't encrypted, and belong to no message. All others have to, or nothing would take
/// them away again: whoever sends one can describe it in another way each time.
fn is_new_from_a_message(file: &MediaSource, fetched: u64) -> bool {
    matches!(file, MediaSource::Encrypted(_)) && fetched > 0
}

fn everything_in(message: &MessageType) -> Vec<Named> {
    // The interface gets the same description, so read it the same way.
    let file = crate::timeline::message_json(message)["file"].take();
    let info = &file["info"];
    let thumbnail = json!({ "file": info["thumbnail_file"] });
    [
        (&thumbnail, &info["thumbnail_info"]["size"], true),
        (&file["source"], &info["size"], false),
    ]
    .into_iter()
    .filter(|(source, ..)| source.to_string().len() <= LONGEST_SOURCE)
    // Nothing that lies at the server in the clear is shown, so nobody fetches it.
    .filter(|(source, ..)| {
        let address = source["url"].as_str();
        address.is_none_or(|url| url.starts_with("mxc://send-queue.localhost/"))
    })
    .filter_map(|(source, size, small)| {
        Some(Named {
            source: serde_json::from_value(source.clone()).ok()?,
            size: size.as_u64(),
            small,
        })
    })
    .collect()
}

fn uri(source: &MediaSource) -> &OwnedMxcUri {
    match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    }
}

/// The whole description, with key and hash. The address alone doesn't say which file it is.
fn name(source: &MediaSource) -> String {
    serde_json::to_string(source).unwrap_or_default()
}

fn is(one: &MediaSource, other: &MediaSource) -> bool {
    // Comparing whole descriptions takes time, and the list of those that aren't here can be long.
    uri(one) == uri(other) && name(one) == name(other)
}

/// How much to take in for a file whose message says this size.
fn at_most(source: &MediaSource, size: Option<u64>, small: bool) -> u64 {
    let most = match source {
        MediaSource::Encrypted(_) if small => LARGEST_SMALL,
        MediaSource::Encrypted(_) => LARGEST,
        MediaSource::Plain(_) if small || size.is_none() => LARGEST_PICTURE,
        MediaSource::Plain(_) => LARGEST,
    };
    size.map_or(most, |size| {
        size.saturating_add(size / 10 + 64 * 1024).min(most)
    })
}

/// Take a file off this device, but nothing else that has the same address. Says whether it's gone.
async fn remove(client: &Client, source: &MediaSource) -> bool {
    let request = MediaRequestParameters {
        source: source.clone(),
        format: MediaFormat::File,
    };
    // Finds it also where earlier versions kept it.
    let cached = client.media().is_cached(&request).await;
    if matches!(cached, Ok(false)) {
        return true;
    }
    let removed = client.media().remove_media_content(&request).await;
    if let Err(error) = &removed {
        tracing::error!("A file is still on this device: {error}");
    }
    removed.is_ok()
}

async fn is_cached(client: &Client, source: &MediaSource) -> bool {
    let request = MediaRequestParameters {
        source: source.clone(),
        format: MediaFormat::File,
    };
    client.media().is_cached(&request).await.unwrap_or(false)
}

/// Get a file from here or from the server, but not more than `most` bytes of
/// it. Also says how much came from the server, whether or not it was the file.
async fn fetch(client: &Client, source: MediaSource, most: u64) -> (Result<Vec<u8>>, u64) {
    let request = MediaRequestParameters {
        source,
        format: MediaFormat::File,
    };
    let progress = SharedObservable::new(TransmissionProgress::default());
    let mut changes = progress.subscribe();
    let media = client.media();
    let bytes = media
        .get_media_content(&request, true)
        .with_recv_progress_observable(progress.clone());
    let too_big = async {
        while let Some(now) = changes.next().await {
            if now.current.max(now.total) as u64 > most {
                return;
            }
        }
        std::future::pending().await
    };
    let result = tokio::select! {
        bytes = bytes => bytes.map_err(Error::from),
        () = too_big => Err(Error::new("too_big", "This file is larger than its message says.")),
    };
    (result, progress.get().current as u64)
}

impl Engine {
    pub(crate) async fn watch_files(&self, active: &Arc<Active>) {
        active.client.set_media_fetcher(Arc::new(Fetcher)).await;
        // The library would forget files that nobody opened for two months, and large ones at once.
        if let Err(error) = active
            .client
            .media()
            .set_media_retention_policy(MediaRetentionPolicy::empty())
            .await
        {
            tracing::error!("Files may not stay on this device: {error}");
        }
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            loop {
                let Some(active) = weak.upgrade() else { return };
                let news = active.files.to_write.clone();
                drop(active);
                news.notified().await;
                tokio::time::sleep(WRITTEN_EVERY).await;
                let Some(active) = weak.upgrade() else { return };
                active.write_waiting().await;
            }
        });
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            loop {
                let Some(active) = weak.upgrade() else { return };
                let news = active.files.to_say.clone();
                drop(active);
                news.notified().await;
                // On a day on which too much comes, that's a thousand times in a row.
                tokio::time::sleep(Duration::from_millis(200)).await;
                let Some(active) = weak.upgrade() else { return };
                engine.emit("media.waiting", active.files_for_later().await);
                drop(active);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        // What didn't get here, because there was no connection or too much on one day.
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let mut no_space = NoSpace::default();
            loop {
                // As soon as there's a connection. Somebody can have the app open for a minute only.
                let Some(mut state) = weak.upgrade().map(|active| active.sync.state()) else {
                    return;
                };
                let running = |state: &State| matches!(state, State::Running);
                let mut online = running(&state.get());
                while !online {
                    match state.next().await {
                        Some(now) => online = running(&now),
                        None => return,
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                let Some(active) = weak.upgrade() else { return };
                // The server doesn't have them any more.
                // By the server's clock. One here that was wrong by a month would give up all of them.
                let today = crate::clock::there_for_sure().map(|there| there.min(now()));
                let last = active.files_last().await;
                let too_old = |one: &Waiting| {
                    !one.gone && today.is_some_and(|now| now.saturating_sub(one.since) > last)
                };
                if active.any_waits(too_old).await {
                    active
                        .change_waiting(|all| {
                            for one in all.iter_mut().filter(|one| too_old(one)) {
                                (one.gone, one.later) = (true, true);
                            }
                        })
                        .await;
                    active.files.to_say.notify_one();
                }
                for file in active.waiting().await.iter().filter(|one| !one.gone) {
                    engine.keep(&active, &file.source).await;
                }
                active.forget_what_is_still_here().await;
                drop(active);
                // Once an hour, and after each break. Not at every one of a bad line: what broke off
                // begins at the start again.
                tokio::time::sleep(Duration::from_secs(60)).await;
                let broke = async {
                    let mut online = running(&state.get());
                    while online {
                        let Some(now) = state.next().await else {
                            return;
                        };
                        online = running(&now);
                    }
                };
                let space = engine.space_again(&weak, &mut no_space);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(60 * 60)) => (),
                    () = broke => (),
                    () = space => (),
                }
            }
        });
    }

    /// Waits until something fits on the disk that didn't before. Somebody who made room wouldn't see their own photo
    /// for an hour otherwise.
    async fn space_again(&self, active: &Weak<Active>, no_space: &mut NoSpace) {
        loop {
            tokio::time::sleep(no_space.pause).await;
            let Some(active) = active.upgrade() else {
                return;
            };
            // Mostly there's none of them, and that's known without the disk.
            let any = |all: &[Waiting]| all.iter().any(|one| one.no_space);
            if !active.look_at_waiting(any).await {
                *no_space = NoSpace::default();
                continue;
            }
            let today = active.fetched_today().await;
            let sizes = active
                .look_at_waiting(|all| {
                    let all = all
                        .iter()
                        .filter(|one| one.no_space && !one.gone && !one.is_too_much(&today));
                    all.map(|one| one.size.unwrap_or(LIMITS.file))
                        .collect::<Vec<_>>()
                })
                .await;
            drop(active);
            let Some(size) = sizes.iter().min().copied() else {
                *no_space = NoSpace::default();
                continue;
            };
            // One of them came since.
            if sizes.len() < no_space.files {
                *no_space = NoSpace::default();
            }
            no_space.files = sizes.len();
            // To find out writes as much as the file has, and to fetch it in vain costs the user's data.
            no_space.pause = (no_space.pause * 2).min(Duration::from_secs(60 * 60));
            // Goes on by itself, or what it writes would stay.
            let dir = self.store_dir();
            let fits = tokio::spawn(async move { has_space(&dir, size.min(LIMITS.file)).await });
            if fits.await.unwrap_or(false) {
                return;
            }
        }
    }

    /// What a message brings along gets here by itself, a moment later.
    pub(crate) async fn keep_files_of(
        &self,
        active: &Arc<Active>,
        event: &OriginalSyncRoomMessageEvent,
        room: &Room,
    ) {
        // A change to a message brings no file of its own.
        if matches!(event.content.relates_to, Some(Relation::Replacement(_))) {
            return;
        }
        let sources = everything_in(&event.content.msgtype);
        if sources.is_empty() {
            return;
        }
        let own = event.sender == room.own_user_id();
        let at = event.origin_server_ts.get().into();
        let files: Vec<_> = sources.iter().map(|one| one.source.clone()).collect();
        let is_new = active
            .claim_files(room.room_id(), &event.event_id, at, &event.sender, files)
            .await;
        if !is_new {
            // The server sends some messages twice.
            let mut missing = false;
            for one in &sources {
                missing |= !is_cached(&active.client, &one.source).await;
            }
            if !missing {
                return;
            }
        }
        let from = (!own).then(|| event.sender.clone());
        active.wait_for_files(&sources, from).await;
        let (engine, again) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            for Named { source: file, .. } in &sources {
                for wait in AGAIN {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    let Some(active) = again.upgrade() else {
                        return;
                    };
                    engine.keep(&active, file).await;
                    if !active
                        .any_waits(|one| !one.later && is(&one.source, file))
                        .await
                    {
                        break;
                    }
                }
            }
        });
    }

    /// Fetch a file that waits, unless it's too much.
    async fn keep(&self, active: &Active, file: &MediaSource) {
        let Ok(_turn) = active.files.turns.acquire().await else {
            return;
        };
        let Some(mut one) = active.what_waits(file).await else {
            return;
        };
        if one.gone {
            return;
        }
        let before = (one.tries, one.no_space);
        let most = at_most(&one.source, one.size, one.small).min(LIMITS.file);
        let enough = one.is_too_much(&active.fetched_today().await);
        // Fetched for nothing every hour it would only cost the person's data.
        if one.no_space && !enough && !has_space(&self.store_dir(), one.size.unwrap_or(most)).await
        {
            return;
        }
        if enough && is_cached(&active.client, &one.source).await {
            // Sent from this device, for example.
            return self.is_here(active, file).await;
        }
        if !enough {
            let claimed = active.is_claimed(file).await;
            let (result, fetched) = active.fetch_once(one.source.clone(), most).await;
            let gone = (claimed || is_new_from_a_message(file, fetched))
                && active.forget_if_unclaimed(file).await;
            active.add_to_today(one.from.clone(), fetched).await;
            match result {
                // Nothing would take it away with its message. It's fetched when somebody opens it.
                Ok(_) if gone => return self.is_here(active, file).await,
                Ok(_) if is_cached(&active.client, &one.source).await => {
                    return self.is_here(active, file).await;
                }
                // It came, and there's no space to keep it.
                Ok(_) => one.no_space = true,
                Err(error) => {
                    tracing::warn!("A file didn't get here: {error}");
                    if error.code == "not_found" {
                        return self.is_gone(active, file).await;
                    }
                    one.failed(&error);
                }
            }
        }
        let later = enough || one.tries >= TRIES || one.no_space;
        let changed = later != one.later;
        // The whole list is written each time, and every file in it is looked at each hour.
        if changed || (one.tries, one.no_space) != before {
            active
                .change_waiting(|all| {
                    if let Some(now) = all.iter_mut().find(|now| is(&now.source, file)) {
                        (now.later, now.tries, now.no_space) = (later, one.tries, one.no_space);
                    }
                })
                .await;
        }
        if changed {
            active.files.to_say.notify_one();
        }
    }

    /// Nothing to wait for any more.
    async fn is_here(&self, active: &Active, file: &MediaSource) {
        // Most files never waited, and to change the list writes all of it.
        let Some(one) = active.what_waits(file).await else {
            return;
        };
        active
            .change_waiting(|all| all.retain(|one| !is(&one.source, file)))
            .await;
        if one.later {
            active.files.to_say.notify_one();
        }
    }

    /// A file for the screen. `size` is what its message says. `unasked` is one that nobody opened:
    /// a small picture in a chat, or someone's face.
    pub(crate) async fn file(
        &self,
        active: &Active,
        source: MediaSource,
        size: Option<u64>,
        unasked: bool,
    ) -> Result<Vec<u8>> {
        let mut from = None;
        if unasked {
            from = active.what_waits(&source).await;
            let from = from.as_ref().and_then(|one| one.from.as_deref());
            let today = active.fetched_today().await;
            if today.is_full(from, size.unwrap_or(0)) && !is_cached(&active.client, &source).await {
                return Err(Error::new("later", "That was enough for one day."));
            }
        }
        let most = at_most(&source, size, unasked);
        let claimed = active.is_claimed(&source).await;
        let (bytes, fetched) = active.fetch_once(source.clone(), most).await;
        if claimed || is_new_from_a_message(&source, fetched) {
            active.forget_if_unclaimed(&source).await;
        }
        if unasked {
            let from = from.and_then(|one| one.from);
            active.add_to_today(from, fetched).await;
        }
        match bytes {
            Ok(bytes) => {
                if active.is_waiting(&source).await && is_cached(&active.client, &source).await {
                    self.is_here(active, &source).await;
                }
                Ok(bytes)
            }
            Err(error) if error.code == "not_found" => {
                self.is_gone(active, &source).await;
                Err(Error::new(
                    "not_found",
                    "The server has deleted this file, and it isn’t on this device.",
                ))
            }
            Err(error) => Err(error),
        }
    }

    /// The server has deleted it. Its message says so from now on.
    async fn is_gone(&self, active: &Active, file: &MediaSource) {
        if !active
            .any_waits(|one| !one.gone && is(&one.source, file))
            .await
        {
            return;
        }
        active
            .change_waiting(|all| {
                for one in all.iter_mut().filter(|one| is(&one.source, file)) {
                    (one.gone, one.later) = (true, true);
                }
            })
            .await;
        active.files.to_say.notify_one();
    }
}

impl Active {
    /// The same file can come by itself and be opened meanwhile. Twice at once, both take twice as long.
    async fn fetch_once(&self, source: MediaSource, most: u64) -> (Result<Vec<u8>>, u64) {
        let turn = {
            let mut all = self.files.on_its_way.lock().expect("not poisoned");
            all.retain(|_, one| one.strong_count() > 0);
            let there = all.get(&name(&source)).and_then(Weak::upgrade);
            there.unwrap_or_else(|| {
                let turn = Arc::<Turn>::default();
                all.insert(name(&source), Arc::downgrade(&turn));
                turn
            })
        };
        let _turn = turn.line.lock().await;
        tokio::select! {
            () = turn.stop.notified() => {
                (Err(Error::new("stopped", "Nobody waits for this file any more.")), 0)
            }
            fetched = fetch(&self.client, source, most) => fetched,
        }
    }

    /// Whoever opened a film closed it again before it was here. It goes on if it was on its way anyway,
    /// or if somebody else waits for it too.
    pub(crate) fn stop_fetching(&self, source: &MediaSource) {
        let all = self.files.on_its_way.lock().expect("not poisoned");
        if let Some(turn) = all.get(&name(source)).and_then(Weak::upgrade)
            && Arc::strong_count(&turn) == 2
        {
            turn.stop.notify_waiters();
        }
    }

    /// Returns whether that worked.
    async fn save(&self, key: &[u8], value: &impl Serialize) -> bool {
        let value = serde_json::to_vec(value).unwrap_or_default();
        let store = self.client.state_store();
        let kept = store.set_custom_value(key, value).await;
        if let Err(error) = &kept {
            tracing::error!("What is known about files couldn't be saved: {error}");
        }
        kept.is_ok()
    }

    async fn saved<T: serde::de::DeserializeOwned>(&self, key: &[u8]) -> Option<T> {
        self.saved_for_sure(key).await.ok().flatten()
    }

    /// Whether it's there, or can't be read right now.
    async fn saved_for_sure<T: serde::de::DeserializeOwned>(
        &self,
        key: &[u8],
    ) -> crate::Result<Option<T>> {
        let saved = self.client.state_store().get_custom_value(key).await?;
        Ok(saved.and_then(|saved| serde_json::from_slice(&saved).ok()))
    }

    async fn waiting(&self) -> Vec<Waiting> {
        self.look_at_waiting(<[_]>::to_vec).await
    }

    async fn any_waits(&self, which: impl Fn(&Waiting) -> bool) -> bool {
        self.look_at_waiting(|all| all.iter().any(which)).await
    }

    async fn what_waits(&self, file: &MediaSource) -> Option<Waiting> {
        self.look_at_waiting(|all| all.iter().find(|one| is(&one.source, file)).cloned())
            .await
    }

    async fn look_at_waiting<T>(&self, look: impl FnOnce(&[Waiting]) -> T) -> T {
        let mut all = self.files.waiting.lock().await;
        if all.is_none() {
            // If it can't be read right now, that isn't kept: the list would be begun anew.
            match self.saved_for_sure(WAITING).await {
                Ok(saved) => {
                    let mut saved: Vec<Waiting> = saved.unwrap_or_default();
                    // From before these weren't shown any more.
                    saved.retain(|one| matches!(one.source, MediaSource::Encrypted(_)));
                    *all = Some(saved);
                }
                Err(error) => tracing::warn!("Nobody knows which files are to come: {error}"),
            }
        }
        look(all.as_deref().unwrap_or_default())
    }

    async fn is_waiting(&self, file: &MediaSource) -> bool {
        self.any_waits(|one| is(&one.source, file)).await
    }

    /// Written at once, and with many changes in a row a moment later.
    async fn change_waiting(&self, change: impl FnOnce(&mut Vec<Waiting>)) {
        self.look_at_waiting(|_| ()).await;
        {
            let mut waiting = self.files.waiting.lock().await;
            let Some(all) = waiting.as_mut() else { return };
            change(all);
        }
        let last = *self.files.written.lock().expect("not poisoned");
        if last.is_some_and(|last| last.elapsed() < WRITTEN_EVERY) {
            self.files.unwritten.store(true, Ordering::SeqCst);
            self.files.to_write.notify_one();
        } else {
            self.write_waiting().await;
        }
    }

    /// Before the app closes or rests.
    pub(crate) async fn write_what_waits(&self) {
        if self.files.unwritten.load(Ordering::SeqCst) {
            self.write_waiting().await;
        }
    }

    async fn write_waiting(&self) {
        *self.files.written.lock().expect("not poisoned") = Some(Instant::now());
        // Held until it's written, or an older list could be written after a newer one.
        let waiting = self.files.waiting.lock().await;
        self.files.unwritten.store(false, Ordering::SeqCst);
        if let Some(all) = waiting.as_ref() {
            self.save(WAITING, all).await;
        }
    }

    /// The files that aren't here and don't come by themselves today, and whether the server has deleted
    /// them.
    pub(crate) async fn files_for_later(&self) -> Vec<Value> {
        self.look_at_waiting(|all| {
            let later = all.iter().filter(|one| one.later);
            later
                .map(|one| json!({ "source": one.source, "gone": one.gone }))
                .collect()
        })
        .await
    }

    async fn fetched_today(&self) -> Fetched {
        let day = now() / DAY;
        let fetched: Option<Fetched> = self.saved(FETCHED).await;
        let today = fetched.filter(|fetched| fetched.day == day);
        today.unwrap_or_else(|| Fetched {
            day,
            ..Default::default()
        })
    }

    async fn add_to_today(&self, from: Option<OwnedUserId>, more: u64) {
        if more > 0 {
            let _guard = self.files.fetched.lock().await;
            let mut fetched = self.fetched_today().await;
            fetched.add(from, more);
            self.save(FETCHED, &fetched).await;
        }
    }

    async fn wait_for_files(&self, files: &[Named], from: Option<OwnedUserId>) {
        self.change_waiting(|all| {
            for Named {
                source,
                size,
                small,
            } in files
            {
                let known = all.iter_mut().find(|one| is(&one.source, source));
                if let Some(one) = known {
                    // And as a small one, which is given up after two megabytes.
                    if one.small && !small {
                        (one.small, one.tries, one.later) = (false, 0, false);
                        one.from.clone_from(&from);
                    }
                    // Anybody in the chat can name somebody else's file, with a size that keeps it from
                    // coming by itself.
                    if let Some(size) = the_likely_one(one.size, *size) {
                        // And with all that others may send in a day used up, it would wait for that.
                        let was_wrong =
                            one.tries > 0 || one.size.is_some_and(|size| size > LIMITS.file);
                        if was_wrong {
                            one.from.clone_from(&from);
                        }
                        (one.size, one.tries, one.later) = (size, 0, false);
                    } else if one.later && one.from != from && one.tries < TRIES {
                        // Whoever named it first can have sent too much today already.
                        one.from.clone_from(&from);
                        one.later = false;
                    }
                } else {
                    all.push(Waiting {
                        source: source.clone(),
                        size: *size,
                        later: false,
                        tries: 0,
                        no_space: false,
                        small: *small,
                        from: from.clone(),
                        since: crate::clock::written_down(),
                        gone: false,
                    });
                }
            }
            drop_oldest(all, from.as_deref());
        })
        .await;
    }

    /// Remember which files came with a message, for when it is deleted.
    /// Says whether that wasn't known yet.
    async fn claim_files(
        &self,
        room: &RoomId,
        message: &EventId,
        at: u64,
        by: &UserId,
        files: Vec<MediaSource>,
    ) -> bool {
        let whose = Whose::In(room.to_owned(), message.to_owned());
        let _guard = self.files.owners.lock().await;
        let Ok((key, before)) = self.files_named_by(&whose).await else {
            return false;
        };
        // Whoever goes through the messages of a chat can be behind, and it was deleted just now.
        if before.is_none()
            && let Some(room) = self.client.get_room(room)
            && crate::disappearing::is_deleted_here(&room, message).await
        {
            return false;
        }
        if let Some(OfMessage::Files(known)) = &before {
            if key != whose.key() && known.iter().map(name).eq(files.iter().map(name)) {
                self.put_in_its_chat(&whose, &key, known).await;
            }
            return false;
        }
        let mut are_kept = true;
        for file in &files {
            let key = format!("{CAME_WITH}{}", name(file));
            let own = Some(by) == self.client.user_id();
            let this = CameWith {
                message: whose.clone(),
                at,
                by: Some(by.to_owned()),
                also: vec![],
            };
            // Without that this message would be the only one that it came with.
            let Ok(first) = self.saved_for_sure::<CameWith>(key.as_bytes()).await else {
                are_kept = false;
                continue;
            };
            match first {
                Some(mut first) => {
                    if first.hear(this) {
                        are_kept &= self.save(key.as_bytes(), &first).await;
                    }
                }
                // What is here already came with a message from before this was remembered, or was
                // sent from here.
                None if own || before.is_some() || !is_cached(&self.client, file).await => {
                    are_kept &= self.save(key.as_bytes(), &this).await;
                }
                None => (),
            }
        }
        if !are_kept || !self.save(key.as_bytes(), &OfMessage::Files(files)).await {
            // On a full disk nobody would know later what goes with the message.
            let mut all = self.not_done.lock().expect("not poisoned");
            all.insert(room.to_owned());
        }
        true
    }

    /// What is written down of a message, and where that stands or is to stand.
    async fn files_named_by(&self, message: &Whose) -> Result<(String, Option<OfMessage>)> {
        let key = message.key();
        let known: Option<OfMessage> = self.saved_for_sure(key.as_bytes()).await?;
        if known.is_none() {
            let earlier = Whose::Somewhere(message.event().to_owned()).key();
            if let Some(known) = self.saved_for_sure(earlier.as_bytes()).await? {
                return Ok((earlier, Some(known)));
            }
        }
        Ok((key, known))
    }

    /// An earlier version wrote down which files came with a message, but not in which chat that is. This
    /// message names just these.
    async fn put_in_its_chat(&self, message: &Whose, earlier: &str, files: &[MediaSource]) {
        for file in files {
            let key = format!("{CAME_WITH}{}", name(file));
            let Ok(Some(mut first)) = self.saved_for_sure::<CameWith>(key.as_bytes()).await else {
                continue;
            };
            if first.put_in_its_chat(message) {
                self.save(key.as_bytes(), &first).await;
            }
        }
        self.save(message.key().as_bytes(), &OfMessage::Files(files.to_vec()))
            .await;
        let store = self.client.state_store();
        let _ = store.remove_custom_value(earlier.as_bytes()).await;
    }

    /// The same for a message that didn't just arrive.
    pub(crate) async fn claim_files_in(&self, room: &RoomId, event: &EventTimelineItem) {
        // As it was sent. An edit is a message of its own, and a later one.
        let first = event.original_json();
        let first =
            first.and_then(|raw| raw.get_field::<RoomMessageEventContent>("content").ok()?);
        let (Some(id), Some(message)) = (event.event_id(), first) else {
            return;
        };
        let files = everything_in(&message.msgtype);
        if !files.is_empty() {
            let files = files.into_iter().map(|one| one.source).collect();
            let at = event.timestamp().get().into();
            self.claim_files(room, id, at, event.sender(), files).await;
        }
    }

    /// Everything that is kept about a message apart from the message itself, which is going too.
    pub(crate) async fn forget_all_of(&self, room: &Room, event: &TimelineEvent) {
        let Some(id) = event.event_id() else { return };
        // A message from before this was remembered, or that nobody has looked at yet.
        let content = event.raw().get_field::<RoomMessageEventContent>("content");
        if let Ok(Some(message)) = content {
            let files = everything_in(&message.msgtype);
            let files: Vec<_> = files.into_iter().map(|one| one.source).collect();
            if !files.is_empty() {
                let at = event.timestamp().map_or(0, |at| at.get().into());
                if let Some(by) = event.sender() {
                    self.claim_files(room.room_id(), &id, at, &by, files).await;
                }
            }
        }
        self.forget_files_of(room.room_id(), &id).await;
        crate::ended::forget(room, &id).await;
    }

    /// Whether a message here names this file.
    async fn is_claimed(&self, file: &MediaSource) -> bool {
        let key = format!("{CAME_WITH}{}", name(file));
        self.saved::<CameWith>(key.as_bytes()).await.is_some()
    }

    /// They were uploaded, and the message with them isn't sent after all.
    pub(crate) async fn forget_cancelled_files(&self, message: &MessageType) {
        for file in everything_in(message) {
            self.forget_if_unclaimed(&file.source).await;
        }
    }

    /// Its message was deleted, or ended, while the file was on its way.
    /// Says whether it's gone.
    async fn forget_if_unclaimed(&self, file: &MediaSource) -> bool {
        let _guard = self.files.owners.lock().await;
        let key = format!("{CAME_WITH}{}", name(file));
        // What can't be read right now says nothing.
        let unclaimed = matches!(
            self.saved_for_sure::<CameWith>(key.as_bytes()).await,
            Ok(None)
        );
        if unclaimed {
            remove(&self.client, file).await;
        }
        unclaimed
    }

    /// Says whether all of them are gone.
    pub(crate) async fn forget_files_of(&self, room: &RoomId, message: &EventId) -> bool {
        let message = Whose::In(room.to_owned(), message.to_owned());
        self.forget_files(&message).await
    }

    async fn forget_files(&self, message: &Whose) -> bool {
        let store = self.client.state_store();
        let _guard = self.files.owners.lock().await;
        // Those that couldn't be removed. What is known of them stays, so that they go the next time.
        let mut left_here = Vec::new();
        let Ok((key, known)) = self.files_named_by(message).await else {
            self.is_still_here(message).await;
            return false;
        };
        match known {
            Some(OfMessage::Files(files)) => {
                for file in &files {
                    let first = format!("{CAME_WITH}{}", name(file));
                    let known = match self.saved_for_sure::<CameWith>(first.as_bytes()).await {
                        Ok(Some(known)) => known,
                        Ok(None) => continue,
                        Err(_) => {
                            left_here.push(file.clone());
                            continue;
                        }
                    };
                    if let Some(left) = known.without(message) {
                        if !self.save(first.as_bytes(), &left).await {
                            left_here.push(file.clone());
                        }
                        continue;
                    }
                    self.change_waiting(|all| all.retain(|one| !is(&one.source, file)))
                        .await;
                    if remove(&self.client, file).await {
                        let _ = store.remove_custom_value(first.as_bytes()).await;
                    } else {
                        left_here.push(file.clone());
                    }
                }
            }
            Some(OfMessage::Addresses(files)) => {
                self.change_waiting(|all| all.retain(|one| !files.contains(uri(&one.source))))
                    .await;
                let mut still = Vec::new();
                for file in files {
                    let media = self.client.media();
                    if media.remove_media_content_for_uri(&file).await.is_err() {
                        still.push(file);
                    }
                }
                if !still.is_empty() {
                    self.save(key.as_bytes(), &OfMessage::Addresses(still))
                        .await;
                    self.is_still_here(message).await;
                    return false;
                }
            }
            None => return true,
        }
        if left_here.is_empty() {
            let _ = store.remove_custom_value(key.as_bytes()).await;
            return true;
        }
        self.save(key.as_bytes(), &OfMessage::Files(left_here))
            .await;
        self.is_still_here(message).await;
        false
    }

    async fn is_still_here(&self, message: &Whose) {
        let (mut later, is_sure) = self.still_here().await;
        later.insert(message.clone());
        self.note_still_here(later, is_sure).await;
    }

    /// And whether that's all of them.
    async fn still_here(&self) -> (BTreeSet<Whose>, bool) {
        let saved = self.saved_for_sure(STILL_HERE).await;
        let is_sure = saved.is_ok();
        let mut all: BTreeSet<_> = saved.ok().flatten().unwrap_or_default();
        let here = self.files.still_here.lock().expect("not poisoned");
        all.extend(here.iter().cloned());
        (all, is_sure)
    }

    async fn note_still_here(&self, all: BTreeSet<Whose>, is_sure: bool) {
        // Those that can't be read right now would be written over.
        if is_sure {
            self.save(STILL_HERE, &all).await;
        }
        *self.files.still_here.lock().expect("not poisoned") = all;
    }

    /// The files of messages that are gone, and that couldn't be removed with them.
    async fn forget_what_is_still_here(&self) {
        let (before, _) = self.still_here().await;
        let mut gone = BTreeSet::new();
        for message in before {
            if self.forget_files(&message).await {
                gone.insert(message);
            }
        }
        if !gone.is_empty() {
            let _guard = self.files.owners.lock().await;
            let (mut left, is_sure) = self.still_here().await;
            left.retain(|message| !gone.contains(message));
            self.note_still_here(left, is_sure).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{owned_mxc_uri, owned_user_id};

    use super::*;

    /// Bob names Alice's file, and the server says that he was first.
    #[test]
    fn a_file_stays_as_long_as_somebody_elses_message_names_it() {
        let named = |message: &str, at, by: &str| CameWith {
            message: Whose::Somewhere(message.try_into().unwrap()),
            at,
            by: Some(by.try_into().unwrap()),
            also: vec![],
        };
        let id = |name: &str| Whose::Somewhere(name.try_into().unwrap());
        let (alice, bob) = ("@alice:example.org", "@bob:example.org");
        let mut file = named("$alices", 10, alice);
        assert!(file.hear(named("$bobs", 5, bob)));
        assert!(!file.hear(named("$bobs2", 4, bob)), "one for each person");
        assert!(!file.hear(named("$later", 20, alice)));
        assert_eq!(file.message, id("$alices"));
        let file = file.without(&id("$later")).unwrap();
        let mut file = file.without(&id("$bobs")).unwrap();
        assert!(file.also.is_empty());
        assert!(file.hear(named("$alices0", 8, alice)));
        assert!(file.without(&id("$alices0")).is_none());

        // Bob's came here first.
        let mut file = named("$bobs", 5, bob);
        assert!(file.hear(named("$alices", 3, alice)));
        let file = file.without(&id("$bobs")).unwrap();
        assert_eq!(file.message, id("$alices"));
        assert!(file.without(&id("$alices")).is_none());
    }

    /// The server gives a message of another chat the same ID, and empties that one.
    #[test]
    fn a_file_belongs_to_a_message_of_its_own_chat() {
        let of = |room: &str| Whose::In(room.try_into().unwrap(), "$same".try_into().unwrap());
        let (here, there) = (of("!here:x"), of("!there:x"));
        assert_ne!(here.key(), there.key());
        let mut file: CameWith =
            serde_json::from_value(json!({ "message": here, "at": 1 })).unwrap();
        file = file.without(&there).unwrap();
        assert!(file.without(&here).is_none());
        // Written down by an earlier version, and then the message showed up in its chat.
        let mut file: CameWith =
            serde_json::from_value(json!({ "message": "$same", "at": 1 })).unwrap();
        assert!(file.put_in_its_chat(&here));
        assert!(!file.put_in_its_chat(&there));
        assert!(file.without(&there).is_some());
        let file: CameWith =
            serde_json::from_value(json!({ "message": "$same", "at": 1 })).unwrap();
        assert!(file.without(&here).is_none());
    }

    #[test]
    fn a_file_may_be_a_little_larger_than_its_message_says() {
        let picture = MediaSource::Plain(owned_mxc_uri!("mxc://example.org/picture"));
        assert_eq!(at_most(&picture, None, false), LARGEST_PICTURE);
        assert_eq!(at_most(&picture, Some(0), false), 64 * 1024);
        assert_eq!(at_most(&picture, Some(10 * MB), false), 11 * MB + 64 * 1024);
        assert_eq!(at_most(&picture, Some(u64::MAX), false), LARGEST);
        // What nobody asked for is small, whatever its message says.
        assert_eq!(at_most(&picture, Some(u64::MAX), true), LARGEST_PICTURE);
        assert_eq!(at_most(&encrypted(), Some(1000), true), 1100 + 64 * 1024);
        assert_eq!(at_most(&encrypted(), Some(u64::MAX), true), LARGEST_SMALL);
        assert_eq!(at_most(&encrypted(), None, true), LARGEST_SMALL);
    }

    fn encrypted() -> MediaSource {
        let file = json!({ "file": {
            "url": "mxc://example.org/file", "v": "v2", "iv": "AAAAAAAAAAAAAAAAAAAAAA",
            "hashes": { "sha256": "A".repeat(43) },
            "key": { "kty": "oct", "key_ops": ["encrypt", "decrypt"], "alg": "A256CTR", "ext": true,
                     "k": "A".repeat(43) },
        } });
        serde_json::from_value(file).unwrap()
    }

    #[test]
    fn nobody_fills_the_list_of_files_that_wait() {
        let (ann, ben) = (owned_user_id!("@ann:x"), owned_user_id!("@ben:x"));
        let waiting = |from: &OwnedUserId, size: usize| Waiting {
            source: encrypted(),
            size: Some(size as u64),
            later: true,
            tries: 0,
            no_space: false,
            small: false,
            from: Some(from.clone()),
            gone: false,
            since: 0,
        };
        let mut all = vec![waiting(&ben, 0)];
        all.extend((0..MOST_WAIT + 5).map(|size| waiting(&ann, size)));
        drop_oldest(&mut all, Some(&ann));
        assert_eq!(all.len(), MOST_WAIT + 1);
        assert_eq!(all[0].from.as_ref(), Some(&ben));
        assert_eq!(all[1].size, Some(5));
        assert!(serde_json::to_string(&encrypted()).unwrap().len() < LONGEST_SOURCE / 2);
    }

    #[test]
    fn what_earlier_versions_knew_about_files_is_still_read() {
        let before: OfMessage = serde_json::from_value(json!(["mxc://example.org/file"])).unwrap();
        assert!(matches!(before, OfMessage::Addresses(files) if files.len() == 1));
        let now = serde_json::to_value(OfMessage::Files(vec![encrypted()])).unwrap();
        let now: OfMessage = serde_json::from_value(now).unwrap();
        assert!(matches!(now, OfMessage::Files(files) if is(&files[0], &encrypted())));
    }

    #[test]
    fn files_wait_after_a_few_tries_or_enough_from_one_person() {
        // As earlier versions saved it.
        let saved = json!({ "source": encrypted(), "size": 1000, "later": true, "tries": 2 });
        let mut file: Waiting = serde_json::from_value(saved).unwrap();
        let mut today: Fetched = serde_json::from_value(json!({ "day": 1, "bytes": 0 })).unwrap();
        assert!(!file.is_too_much(&today));
        // A full disk, or a server that's away, is nothing against the file.
        for code in ["disk_full", "offline", "server", "slow_down"] {
            for _ in 0..TRIES {
                file.failed(&Error::new(code, ""));
            }
            assert!(!file.is_too_much(&today));
            assert_eq!(file.no_space, code == "disk_full");
        }
        file.failed(&Error::new("unknown", ""));
        assert!(file.is_too_much(&today));
        file.tries = 0;

        let (ann, bob) = (owned_user_id!("@ann:x"), owned_user_id!("@bob:x"));
        file.from = Some(ann.clone());
        today.add(Some(ann), LIMITS.day / 2 - 999);
        assert!(file.is_too_much(&today));
        file.from = Some(bob.clone());
        assert!(!file.is_too_much(&today));
        today.add(Some(bob), LIMITS.day / 4);
        assert!(file.is_too_much(&today));
        // The next one still has some room.
        file.from = Some(owned_user_id!("@cid:x"));
        assert!(!file.is_too_much(&today));
        today.add(None, LIMITS.day / 4 - 999);
        file.from = None;
        assert!(!file.is_too_much(&today));
        today.add(None, 999);
        assert!(file.is_too_much(&today));
    }

    /// Somebody else in the chat names the file, too, and says that it's tiny or endless.
    #[test]
    fn a_wrong_size_keeps_no_file_from_coming() {
        let limit = LIMITS.file;
        let right = Some(5000);
        for wrong in [Some(1), Some(limit + 1)] {
            assert_eq!(the_likely_one(wrong, right), Some(right));
            assert_eq!(the_likely_one(right, wrong), None);
            assert_eq!(the_likely_one(wrong, None), Some(None));
        }
        assert_eq!(the_likely_one(right, right), None);
        assert_eq!(the_likely_one(None, Some(limit + 1)), None);
    }
}
