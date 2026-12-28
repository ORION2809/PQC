//! Keeps the pictures, voice messages and files of a chat on the device.
//!
//! The server deletes them after a while, so whatever isn't here by then is gone.
//! They are fetched when their message arrives. Very large ones, and more than
//! enough in one day, wait until someone opens them: otherwise anyone in a chat
//! could fill the device. The interface says so next to them.

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use matrix_sdk::{
    BoxFuture, Client, Room, SharedObservable, TransmissionProgress,
    config::RequestConfig,
    deserialized_responses::EncryptionInfo,
    media::{
        DefaultMediaFetcher, MediaFetcher, MediaFormat, MediaRequestParameters,
        MediaRetentionPolicy,
    },
    ruma::{
        EventId, OwnedMxcUri,
        events::room::{
            MediaSource,
            message::{MessageType, OriginalSyncRoomMessageEvent},
            redaction::SyncRoomRedactionEvent,
        },
    },
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, Semaphore};

use crate::{Active, Engine, Error, Result, disappearing::now};

/// How long a file may take without a single new byte. A whole file has no limit, since nobody
/// knows how big it is or how slow the line. But a connection can die without a word, and then a
/// picture was never there until the app started again.
const SILENCE: Duration = Duration::from_secs(45);
/// When a file didn't get here by itself, it's asked for again after these many seconds.
const AGAIN: [u64; 4] = [0, 20, 120, 900];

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
/// Followed by the message: which files belong to it.
const OF_MESSAGE: &str = "nacre.files.of.";
const MB: u64 = 1024 * 1024;
const DAY: u64 = 24 * 60 * 60 * 1000;
const PHONE: bool = cfg!(any(target_os = "android", target_os = "ios"));
/// Nothing larger is taken in, also when someone asks for it: it has to fit in memory.
const LARGEST: u64 = if PHONE { 200 * MB } else { 500 * MB };
/// Pictures of people and chats are small and have no message that says how large.
const LARGEST_PICTURE: u64 = 20 * MB;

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
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Fetched {
    day: u64,
    bytes: u64,
}

pub(crate) struct Files {
    waiting: Mutex<Option<Vec<Waiting>>>,
    fetched: Mutex<()>,
    turns: Semaphore,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            waiting: Default::default(),
            fetched: Default::default(),
            turns: Semaphore::new(2),
        }
    }
}

fn everything_in(message: &MessageType) -> Vec<(MediaSource, Option<u64>)> {
    // The interface gets the same description, so read it the same way.
    let file = crate::timeline::message_json(message)["file"].take();
    let info = &file["info"];
    let thumbnail = json!({ "file": info["thumbnail_file"] });
    [
        (&thumbnail, &info["thumbnail_info"]["size"]),
        (&file["source"], &info["size"]),
    ]
    .into_iter()
    .filter_map(|(source, size)| {
        let source = serde_json::from_value(source.clone()).ok()?;
        Some((source, size.as_u64()))
    })
    .collect()
}

fn uri(source: &MediaSource) -> &OwnedMxcUri {
    match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    }
}

/// How much to take in for a file whose message says this size.
fn at_most(source: &MediaSource, size: Option<u64>) -> u64 {
    match (size, source) {
        (Some(size), _) => size.saturating_add(size / 10 + 64 * 1024).min(LARGEST),
        (None, MediaSource::Encrypted(_)) => LARGEST,
        (None, MediaSource::Plain(_)) => LARGEST_PICTURE,
    }
}

async fn is_cached(client: &Client, source: &MediaSource) -> bool {
    let request = MediaRequestParameters {
        source: source.clone(),
        format: MediaFormat::File,
    };
    let cached = client.media().get_cached_media_content(&request).await;
    cached.is_ok_and(|bytes| bytes.is_some())
}

/// Get a file from here or from the server, but not more than `most` bytes of
/// it. Also says how much came from the server.
async fn fetch(client: &Client, source: MediaSource, most: u64) -> Result<(Vec<u8>, u64)> {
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
    tokio::select! {
        bytes = bytes => Ok((bytes?, progress.get().current as u64)),
        () = too_big => Err(Error::new("too_big", "This file is larger than its message says.")),
    }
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
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.client.add_event_handler(
            move |event: OriginalSyncRoomMessageEvent, info: Option<EncryptionInfo>, _: Room| {
                let (engine, weak) = (engine.clone(), weak.clone());
                async move {
                    let (Some(active), Some(_)) = (weak.upgrade(), info) else {
                        return;
                    };
                    let sources = everything_in(&event.content.msgtype);
                    if sources.is_empty() {
                        return;
                    }
                    active.remember_files(&event.event_id, &sources).await;
                    // Not here: messages wait until this function is through.
                    let again = weak.clone();
                    active.spawn(async move {
                        for (source, _) in sources {
                            let file = uri(&source);
                            for wait in AGAIN {
                                tokio::time::sleep(Duration::from_secs(wait)).await;
                                let Some(active) = again.upgrade() else {
                                    return;
                                };
                                engine.keep(&active, file).await;
                                let waiting = active.waiting().await;
                                let mut waiting = waiting.iter().filter(|one| !one.later);
                                if !waiting.any(|one| uri(&one.source) == file) {
                                    break;
                                }
                            }
                        }
                    });
                }
            },
        );
        // A message that is deleted takes its files along.
        let weak = Arc::downgrade(active);
        active
            .client
            .add_event_handler(move |event: SyncRoomRedactionEvent, room: Room| {
                let weak = weak.clone();
                async move {
                    let rules = room.clone_info().room_version_rules_or_default().redaction;
                    if let (Some(active), Some(message)) = (weak.upgrade(), event.redacts(&rules)) {
                        active.forget_files_of(message).await;
                    }
                }
            });

        // What didn't get here, because there was no connection or too much on one day.
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(active) = weak.upgrade() else { return };
                for file in active.waiting().await {
                    engine.keep(&active, uri(&file.source)).await;
                }
                drop(active);
                tokio::time::sleep(Duration::from_secs(60 * 60)).await;
            }
        });
    }

    /// Fetch a file that waits, unless it's too much.
    async fn keep(&self, active: &Active, file: &OwnedMxcUri) {
        let Ok(_turn) = active.files.turns.acquire().await else {
            return;
        };
        let find = |all: Vec<Waiting>| all.into_iter().find(|one| uri(&one.source) == file);
        let Some(mut one) = find(active.waiting().await) else {
            return;
        };
        let most = at_most(&one.source, one.size).min(LIMITS.file);
        let enough = one.size.is_some_and(|size| size > LIMITS.file)
            || active
                .fetched_today(0)
                .await
                .saturating_add(one.size.unwrap_or(0))
                > LIMITS.day;
        if enough && is_cached(&active.client, &one.source).await {
            // Sent from this device, for example.
            return self.is_here(active, file).await;
        }
        if !enough {
            match fetch(&active.client, one.source.clone(), most).await {
                Ok((_, fetched)) => {
                    active.fetched_today(fetched).await;
                    return self.is_here(active, file).await;
                }
                Err(error) => {
                    tracing::warn!("A file didn't get here: {error}");
                    if error.code == "not_found" {
                        return self.is_here(active, file).await;
                    }
                    one.tries += u8::from(error.code != "offline");
                }
            }
        }
        let later = enough || one.tries > 2;
        let changed = later != one.later;
        active
            .change_waiting(|all| {
                if let Some(now) = all.iter_mut().find(|now| uri(&now.source) == file) {
                    (now.later, now.tries) = (later, one.tries);
                }
            })
            .await;
        if changed {
            self.emit("media.waiting", active.files_for_later().await);
        }
    }

    /// Nothing to wait for any more.
    async fn is_here(&self, active: &Active, file: &OwnedMxcUri) {
        let later = active.files_for_later().await;
        active
            .change_waiting(|all| all.retain(|one| uri(&one.source) != file))
            .await;
        let now = active.files_for_later().await;
        if now != later {
            self.emit("media.waiting", now);
        }
    }

    /// A file that someone wants to see. `size` is what its message says.
    pub(crate) async fn file(
        &self,
        active: &Active,
        source: MediaSource,
        size: Option<u64>,
    ) -> Result<Vec<u8>> {
        let file = uri(&source).clone();
        let most = at_most(&source, size);
        let (bytes, _) = fetch(&active.client, source, most).await?;
        self.is_here(active, &file).await;
        Ok(bytes)
    }
}

impl Active {
    async fn save(&self, key: &[u8], value: &impl Serialize) {
        let value = serde_json::to_vec(value).unwrap_or_default();
        let store = self.client.state_store();
        if let Err(error) = store.set_custom_value(key, value).await {
            tracing::error!("What is known about files couldn't be saved: {error}");
        }
    }

    async fn saved<T: serde::de::DeserializeOwned>(&self, key: &[u8]) -> Option<T> {
        let saved = self.client.state_store().get_custom_value(key).await;
        serde_json::from_slice(&saved.ok().flatten()?).ok()
    }

    async fn waiting(&self) -> Vec<Waiting> {
        let mut all = self.files.waiting.lock().await;
        if all.is_none() {
            *all = Some(self.saved(WAITING).await.unwrap_or_default());
        }
        all.clone().unwrap_or_default()
    }

    async fn change_waiting(&self, change: impl FnOnce(&mut Vec<Waiting>)) {
        self.waiting().await;
        let mut waiting = self.files.waiting.lock().await;
        let Some(all) = waiting.as_mut() else { return };
        change(all);
        self.save(WAITING, all).await;
    }

    /// The addresses of the files that aren't here and don't come by themselves today.
    pub(crate) async fn files_for_later(&self) -> Vec<OwnedMxcUri> {
        let all = self.waiting().await;
        let later = all.iter().filter(|one| one.later);
        later.map(|one| uri(&one.source).clone()).collect()
    }

    /// Adds to what was fetched today, and says how much that is.
    async fn fetched_today(&self, more: u64) -> u64 {
        let _guard = self.files.fetched.lock().await;
        let mut fetched: Fetched = self.saved(FETCHED).await.unwrap_or_default();
        if fetched.day != now() / DAY {
            fetched = Fetched {
                day: now() / DAY,
                bytes: 0,
            };
        }
        if more > 0 {
            fetched.bytes = fetched.bytes.saturating_add(more);
            self.save(FETCHED, &fetched).await;
        }
        fetched.bytes
    }

    async fn remember_files(&self, message: &EventId, files: &[(MediaSource, Option<u64>)]) {
        let uris: Vec<_> = files.iter().map(|(source, _)| uri(source)).collect();
        let key = format!("{OF_MESSAGE}{message}");
        self.save(key.as_bytes(), &uris).await;
        self.change_waiting(|all| {
            for (source, size) in files {
                all.retain(|one| uri(&one.source) != uri(source));
                all.push(Waiting {
                    source: source.clone(),
                    size: *size,
                    later: false,
                    tries: 0,
                });
            }
        })
        .await;
    }

    pub(crate) async fn forget_files_of(&self, message: &EventId) {
        let key = format!("{OF_MESSAGE}{message}");
        let Some(files) = self.saved::<Vec<OwnedMxcUri>>(key.as_bytes()).await else {
            return;
        };
        self.change_waiting(|all| all.retain(|one| !files.contains(uri(&one.source))))
            .await;
        for file in &files {
            let _ = self.client.media().remove_media_content_for_uri(file).await;
        }
        let store = self.client.state_store();
        let _ = store.remove_custom_value(key.as_bytes()).await;
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::owned_mxc_uri;

    use super::*;

    #[test]
    fn a_file_may_be_a_little_larger_than_its_message_says() {
        let picture = MediaSource::Plain(owned_mxc_uri!("mxc://example.org/picture"));
        assert_eq!(at_most(&picture, None), LARGEST_PICTURE);
        assert_eq!(at_most(&picture, Some(0)), 64 * 1024);
        assert_eq!(at_most(&picture, Some(10 * MB)), 11 * MB + 64 * 1024);
        assert_eq!(at_most(&picture, Some(u64::MAX)), LARGEST);
    }
}
