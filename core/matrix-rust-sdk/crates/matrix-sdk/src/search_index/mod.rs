// Copyright 2025 The Matrix.org Foundation C.I.C.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The search index is an abstraction layer in the matrix-sdk for the
//! matrix-sdk-search crate. It provides a [`SearchIndex`] which wraps
//! multiple [`RoomIndex`].

use std::{
    collections::hash_map::HashMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    thread::available_parallelism,
    time::Duration,
};

use futures_util::{StreamExt as _, future::join_all, stream};
use matrix_sdk_base::deserialized_responses::TimelineEvent;
use matrix_sdk_search::{
    error::IndexError,
    index::{
        IndexableEvent, RoomIndex, RoomIndexOperation, SearchResult,
        builder::{RoomIndexBuilder, directory_name},
    },
};
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedRoomId, RoomId,
    events::{
        AnySyncMessageLikeEvent, AnySyncTimelineEvent,
        poll::{
            start::SyncPollStartEvent,
            unstable_start::{SyncUnstablePollStartEvent, UnstablePollStartEventContent},
        },
        room::{
            message::{MessageType, OriginalSyncRoomMessageEvent, Relation, SyncRoomMessageEvent},
            redaction::SyncRoomRedactionEvent,
        },
        sticker::SyncStickerEvent,
    },
    room_version_rules::RedactionRules,
    time::Instant,
};
use tokio::{
    sync::{Mutex, MutexGuard, Notify},
    task::spawn_blocking,
};
use tracing::{debug, warn};

use crate::event_cache::{EventCacheError, RoomEventCache, edits::latest_valid_edit};

type Key = String;

/// Marker file, in the search index directory, telling that the events saved in
/// the event cache store have been indexed. Bump it when the index format
/// changes, so the events get indexed again.
pub(crate) const REINDEX_MARKER: &str = "reindexed-v1";

/// Type of location to store [`RoomIndex`]
#[derive(Clone, Debug)]
pub enum SearchIndexStoreKind {
    /// Store unencrypted in file system folder
    UnencryptedDirectory(PathBuf),
    /// Store encrypted, with the given high-entropy key, in file system folder
    EncryptedDirectory(PathBuf, Key),
    /// Store in memory
    InMemory,
}

impl SearchIndexStoreKind {
    /// Where the index of a room can be: under its name, or under the one that
    /// encrypted ones had before.
    fn directories_of(&self, room_id: &RoomId) -> Vec<PathBuf> {
        match self {
            Self::UnencryptedDirectory(path) => vec![path.join(directory_name(room_id, None))],
            Self::EncryptedDirectory(path, key) => {
                [Some(key.as_str()), None].map(|key| path.join(directory_name(room_id, key))).into()
            }
            Self::InMemory => vec![],
        }
    }
}

/// Object that handles inteeraction with [`RoomIndex`]'s for search
#[derive(Clone, Debug)]
pub struct SearchIndex {
    /// HashMap that links each joined room to its RoomIndex
    room_indexes: Arc<Mutex<HashMap<OwnedRoomId, RoomIndex>>>,

    /// Base directory that stores the directories for each RoomIndex
    search_index_store_kind: SearchIndexStoreKind,

    /// Not part of the upstream SDK: says that [`Self::began_anew`] has news.
    /// A search can find that out, long before the next message comes.
    anew: Arc<Notify>,

    /// Not part of the upstream SDK: when the indexes were closed last, see
    /// [`Self::close_now_and_then`].
    closed: Arc<std::sync::Mutex<Instant>>,
}

/// An open index has all its files in memory, decrypted. A search opens those of
/// all rooms, and without this they would stay there for as long as the process
/// runs.
const CLOSED_AFTER: Duration = Duration::from_secs(10 * 60);

impl SearchIndex {
    /// Create a new [`SearchIndex`]
    pub fn new(
        room_indexes: Arc<Mutex<HashMap<OwnedRoomId, RoomIndex>>>,
        search_index_store_kind: SearchIndexStoreKind,
    ) -> Self {
        Self {
            room_indexes,
            search_index_store_kind,
            anew: Arc::default(),
            closed: Arc::new(std::sync::Mutex::new(Instant::now())),
        }
    }

    /// The directory the room indexes are stored in, if they are stored on
    /// disk.
    pub(crate) fn directory(&self) -> Option<&Path> {
        match &self.search_index_store_kind {
            SearchIndexStoreKind::UnencryptedDirectory(path)
            | SearchIndexStoreKind::EncryptedDirectory(path, _) => Some(path),
            SearchIndexStoreKind::InMemory => None,
        }
    }

    /// The disk size of the room indexes, if they are stored on disk.
    pub(crate) fn size(&self) -> Option<usize> {
        fn dir_size(path: &Path) -> std::io::Result<u64> {
            let mut size = 0;
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let metadata = entry.metadata()?;
                size += if metadata.is_dir() { dir_size(&entry.path())? } else { metadata.len() };
            }
            Ok(size)
        }

        let size = dir_size(self.directory()?).ok()?;
        usize::try_from(size).ok()
    }

    /// Delete all the room indexes, from memory and from disk, along with the
    /// reindex marker. Any other file in the directory is kept, so it can be
    /// shared with other data, like the stores.
    pub async fn clear(&self) -> std::io::Result<()> {
        // Hold the lock, so no index is opened or written to meanwhile.
        let mut room_indexes = self.room_indexes.lock().await;

        // Drop the open indexes, so their files are closed before deletion.
        room_indexes.clear();

        let Some(directory) = self.directory() else { return Ok(()) };

        let entries = match std::fs::read_dir(directory) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };

        for entry in entries {
            let entry = entry?;

            if entry.file_name() == REINDEX_MARKER {
                std::fs::remove_file(entry.path())?;
            } else if entry.file_type()?.is_dir()
                && entry.file_name().to_str().is_some_and(|name| RoomId::parse(name).is_ok())
            {
                // Room indexes are stored in directories named after their
                // room.
                std::fs::remove_dir_all(entry.path())?;
            }
        }

        Ok(())
    }

    /// Delete the index of a room, from memory and from disk.
    pub(crate) async fn forget_room(&self, room_id: &RoomId) -> std::io::Result<()> {
        // Hold the lock, so the index isn't opened or written to meanwhile.
        let mut room_indexes = self.room_indexes.lock().await;
        // Its files are closed before deletion.
        room_indexes.remove(room_id);

        for directory in self.search_index_store_kind.directories_of(room_id) {
            match std::fs::remove_dir_all(directory) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        Ok(())
    }

    /// Acquire [`SearchIndexGuard`] for this [`SearchIndex`].
    pub async fn lock(&self) -> SearchIndexGuard<'_> {
        SearchIndexGuard {
            index_map: self.room_indexes.lock().await,
            search_index_store_kind: &self.search_index_store_kind,
            anew: &self.anew,
        }
    }

    /// Open the indexes of the given rooms that exist on disk but aren't open
    /// yet, concurrently and without holding the lock, instead of one by one
    /// when they are first searched.
    pub(crate) async fn open_indexes(&self, room_ids: impl Iterator<Item = OwnedRoomId>) {
        let to_open: Vec<_> = {
            let guard = self.lock().await;
            room_ids
                .filter(|room_id| {
                    !guard.index_map.contains_key(room_id) && guard.has_index(room_id)
                })
                .collect()
        };

        let concurrency = available_parallelism().map_or(1, NonZeroUsize::get);

        let mut opened = stream::iter(to_open)
            .map(|room_id| {
                let store_kind = self.search_index_store_kind.clone();
                spawn_blocking(move || {
                    let index = create_index(&store_kind, &room_id)
                        .and_then(|index| index.warm_up().map(|()| index));
                    (room_id, index)
                })
            })
            .buffer_unordered(concurrency);

        while let Some(task) = opened.next().await {
            match task.expect("Task join error") {
                // Keep the index opened meanwhile by the indexer, if any.
                (room_id, Ok(index)) => {
                    let anew = index.has_begun_anew();
                    let mut all = self.room_indexes.lock().await;
                    if let Err(err) = all.entry(room_id).or_insert(index).clean() {
                        warn!("Couldn't clean a search index: {err}");
                    }
                    drop(all);
                    // Not before it's in there, or whoever hears of it finds nothing.
                    if anew {
                        self.anew.notify_one();
                    }
                }
                // The search will try again and report the error.
                (room_id, Err(err)) => warn!(%room_id, "Failed to open the search index: {err}"),
            }
        }
    }

    /// Same as [`SearchIndexGuard::bulk_handle_timeline_event`], but only
    /// locks the index once the events are parsed: parsing waits on the event
    /// cache, and searches need the lock meanwhile.
    pub(crate) async fn bulk_handle_timeline_event<T>(
        &self,
        events: T,
        room_cache: &RoomEventCache,
        room_id: &RoomId,
        redaction_rules: &RedactionRules,
    ) -> Result<(), IndexError>
    where
        T: Iterator<Item = TimelineEvent>,
    {
        let operations = parse_timeline_events(events, room_cache, redaction_rules).await?;
        self.close_now_and_then(CLOSED_AFTER).await;
        self.lock().await.bulk_execute(operations, room_id)
    }

    /// Not part of the upstream SDK: close all indexes if that wasn't done for so
    /// long. The next message or search opens those that it needs.
    async fn close_now_and_then(&self, after: Duration) {
        if matches!(self.search_index_store_kind, SearchIndexStoreKind::InMemory)
            || self.closed.lock().unwrap().elapsed() < after
        {
            return;
        }
        *self.closed.lock().unwrap() = Instant::now();
        self.room_indexes.lock().await.retain(|_, index| index.has_to_stay());
    }

    /// Not part of the upstream SDK: see [`Self::anew`].
    pub(crate) fn news_of_anew(&self) -> Arc<Notify> {
        self.anew.clone()
    }

    /// Not part of the upstream SDK: the rooms whose index couldn't be opened
    /// since the last time that somebody asked. What was in it has to come again.
    pub(crate) async fn began_anew(&self) -> Vec<OwnedRoomId> {
        let mut all = self.room_indexes.lock().await;
        all.iter_mut()
            .filter_map(|(room_id, index)| index.take_began_anew().then(|| room_id.clone()))
            .collect()
    }

    /// Not part of the upstream SDK: bring the index in line with all events
    /// of a room, whatever it has of them. The process can have ended after
    /// they were stored and before they got here, and nothing else would bring
    /// them again: no search would find a new message, and one that was
    /// changed or deleted would be found by its old words for ever.
    pub(crate) async fn index_again(
        &self,
        events: Vec<TimelineEvent>,
        room_cache: &RoomEventCache,
        room_id: &RoomId,
        redaction_rules: &RedactionRules,
    ) -> Result<(), IndexError> {
        const AT_ONCE: usize = 256;

        for events in events.chunks(AT_ONCE) {
            let mut operations =
                parse_timeline_events(events.iter().cloned(), room_cache, redaction_rules).await?;
            for operation in &mut operations {
                // An older version can be there.
                if let RoomIndexOperation::Add(event) = operation {
                    *operation = RoomIndexOperation::Edit(
                        event.original_event_id().to_owned(),
                        event.clone(),
                    );
                }
            }
            self.lock().await.bulk_execute(operations, room_id)?;
        }

        self.lock().await.is_whole_again(room_id);
        Ok(())
    }
}

/// Object that represents an acquired [`SearchIndex`].
#[derive(Debug)]
pub struct SearchIndexGuard<'a> {
    /// Guard around the [`RoomIndex`] map
    index_map: MutexGuard<'a, HashMap<OwnedRoomId, RoomIndex>>,

    /// Base directory that stores the directories for each RoomIndex
    search_index_store_kind: &'a SearchIndexStoreKind,

    /// See [`SearchIndex::anew`].
    anew: &'a Notify,
}

fn create_index(
    search_index_store_kind: &SearchIndexStoreKind,
    room_id: &RoomId,
) -> Result<RoomIndex, IndexError> {
    let index = match search_index_store_kind {
        SearchIndexStoreKind::UnencryptedDirectory(path) => {
            RoomIndexBuilder::new_on_disk(path.to_path_buf(), room_id).unencrypted().build()?
        }
        SearchIndexStoreKind::EncryptedDirectory(path, key) => {
            RoomIndexBuilder::new_on_disk(path.to_path_buf(), room_id).encrypted(key).build()?
        }
        SearchIndexStoreKind::InMemory => RoomIndexBuilder::new_in_memory(room_id).build(),
    };
    Ok(index)
}

impl SearchIndexGuard<'_> {
    /// The index of a room, whether or not it's open already.
    fn open(&mut self, room_id: &RoomId) -> Result<&mut RoomIndex, IndexError> {
        if !self.index_map.contains_key(room_id) {
            let mut index = create_index(self.search_index_store_kind, room_id)?;
            // The process can have ended before the words of deleted messages were gone from
            // the files.
            if let Err(error) = index.clean() {
                warn!("Couldn't clean a search index: {error}");
            }
            if index.has_begun_anew() {
                self.anew.notify_one();
            }
            self.index_map.insert(room_id.to_owned(), index);
        }
        Ok(self.index_map.get_mut(room_id).expect("index should exist"))
    }

    /// Handle a [`RoomIndexOperation`] in the [`RoomIndex`] of a given
    /// [`RoomId`]
    ///
    /// This which will add/remove/edit an event in the index based on the event
    /// type.
    ///
    /// Prefer [`SearchIndexGuard::bulk_execute`] for multiple operations.
    pub(crate) fn execute(
        &mut self,
        operation: RoomIndexOperation,
        room_id: &RoomId,
    ) -> Result<(), IndexError> {
        let index = self.open(room_id)?;

        index.execute(operation)
    }

    /// Not part of the upstream SDK: see [`SearchIndex::began_anew`].
    fn is_whole_again(&mut self, room_id: &RoomId) {
        if let Some(index) = self.index_map.get_mut(room_id) {
            index.is_whole_again();
        }
    }

    /// Whether a [`RoomIndex`] exists for this room, in memory or on disk.
    fn has_index(&self, room_id: &RoomId) -> bool {
        self.index_map.contains_key(room_id)
            || self.search_index_store_kind.directories_of(room_id).iter().any(|dir| dir.exists())
    }

    /// Handle a [`RoomIndexOperation`] in the [`RoomIndex`] of a given
    /// [`RoomId`]
    ///
    /// This which will add/remove/edit an event in the index based on the event
    /// type.
    pub(crate) fn bulk_execute(
        &mut self,
        operations: Vec<RoomIndexOperation>,
        room_id: &RoomId,
    ) -> Result<(), IndexError> {
        // Don't create an index (which is costly) for nothing.
        if operations.is_empty() {
            return Ok(());
        }

        let index = self.open(room_id)?;

        index.bulk_execute(operations)
    }

    /// Search a [`Room`]'s index for the query and return at most
    /// max_number_of_results results.
    pub(crate) fn search(
        &mut self,
        query: &str,
        max_number_of_results: usize,
        pagination_offset: Option<usize>,
        room_id: &RoomId,
    ) -> Result<SearchResult, IndexError> {
        // Nothing was ever indexed for this room: don't create an index (which
        // is costly) only to find it empty.
        if !self.has_index(room_id) {
            return Ok(SearchResult { total_count: 0, events: Vec::new() });
        }

        let index = self.open(room_id)?;

        index.search(query, max_number_of_results, pagination_offset)
    }

    /// Given a [`TimelineEvent`] this function will derive a
    /// [`RoomIndexOperation`], if it should be handled, and execute it;
    /// returning the result.
    ///
    /// Prefer [`SearchIndexGuard::bulk_handle_timeline_event`] for multiple
    /// events.
    pub async fn handle_timeline_event(
        &mut self,
        event: TimelineEvent,
        room_cache: &RoomEventCache,
        room_id: &RoomId,
        redaction_rules: &RedactionRules,
    ) -> Result<(), IndexError> {
        if let Some(index_operation) =
            parse_timeline_event(room_cache, event, redaction_rules).await?
        {
            self.execute(index_operation, room_id)
        } else {
            Ok(())
        }
    }

    /// Run [`SearchIndexGuard::handle_timeline_event`] for multiple
    /// [`TimelineEvent`].
    pub async fn bulk_handle_timeline_event<T>(
        &mut self,
        events: T,
        room_cache: &RoomEventCache,
        room_id: &RoomId,
        redaction_rules: &RedactionRules,
    ) -> Result<(), IndexError>
    where
        T: Iterator<Item = TimelineEvent>,
    {
        let operations = parse_timeline_events(events, room_cache, redaction_rules).await?;
        self.bulk_execute(operations, room_id)
    }
}

/// What an event does to the index, if anything.
///
/// Not part of the upstream SDK, where a store that can't be read (its disk is
/// full, for example) looks like an event without text. Such an event would
/// never be found: nothing else brings it to the index.
type Parsed = Result<Option<RoomIndexOperation>, IndexError>;

fn unreadable(error: EventCacheError) -> IndexError {
    IndexError::IO(std::io::Error::other(error))
}

/// Derive the [`RoomIndexOperation`]s to execute for the given events.
async fn parse_timeline_events(
    events: impl Iterator<Item = TimelineEvent>,
    room_cache: &RoomEventCache,
    redaction_rules: &RedactionRules,
) -> Result<Vec<RoomIndexOperation>, IndexError> {
    let futures = events.map(|ev| parse_timeline_event(room_cache, ev, redaction_rules));
    join_all(futures).await.into_iter().filter_map(Result::transpose).collect()
}

/// Given an event id this function returns the most recent edit on said event
/// or the event itself if there are no edits.
async fn get_most_recent_edit(
    cache: &RoomEventCache,
    original: &EventId,
) -> Result<Option<OriginalSyncRoomMessageEvent>, IndexError> {
    use ruma::events::{AnySyncTimelineEvent, relation::RelationType};

    let Some((original_ev, related)) = cache
        .find_event_with_relations(original, Some(vec![RelationType::Replacement]))
        .await
        .map_err(unreadable)?
    else {
        debug!("Couldn't find relations for {}", original);
        return Ok(None);
    };

    // Only index valid replacements (matching sender, type, etc.); otherwise
    // anyone could rewrite another user's indexed message. Fall back to the
    // original event when there is no valid edit.
    let latest = latest_valid_edit(&original_ev, related).unwrap_or(original_ev);

    Ok(match latest.raw().deserialize() {
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(latest))) => {
            latest.as_original().cloned()
        }
        _ => None,
    })
}

/// Indexable text for a media message: its filename plus any caption.
fn media_body(filename: &str, caption: Option<&str>) -> String {
    match caption {
        Some(caption) => format!("{filename} {caption}"),
        None => filename.to_owned(),
    }
}

/// Extract the searchable text from a room message, or `None` if its type
/// carries no text to index.
fn room_message_body(msgtype: &MessageType) -> Option<String> {
    match msgtype {
        MessageType::Text(content) => Some(content.body.clone()),
        MessageType::Emote(content) => Some(content.body.clone()),
        MessageType::Notice(content) => Some(content.body.clone()),
        MessageType::ServerNotice(content) => Some(content.body.clone()),
        MessageType::Location(content) => Some(content.body.clone()),
        MessageType::Image(content) => Some(media_body(content.filename(), content.caption())),
        MessageType::Video(content) => Some(media_body(content.filename(), content.caption())),
        MessageType::Audio(content) => Some(media_body(content.filename(), content.caption())),
        MessageType::File(content) => Some(media_body(content.filename(), content.caption())),
        _ => None,
    }
}

/// Build an [`IndexableEvent`] from a room message, or `None` if its type
/// carries no searchable text.
fn indexable_from_room_message(
    event: &OriginalSyncRoomMessageEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
) -> Option<IndexableEvent> {
    let body = room_message_body(&event.content.msgtype)?;
    let original_event_id = match &event.content.relates_to {
        Some(Relation::Replacement(replacement)) => replacement.event_id.clone(),
        _ => event.event_id.clone(),
    };

    Some(IndexableEvent::new(
        event.event_id.clone(),
        original_event_id,
        event.sender.clone(),
        timestamp,
        body,
    ))
}

/// If the given [`OriginalSyncRoomMessageEvent`] is an edit we make an
/// [`RoomIndexOperation::Edit`] with the new most recent version of the
/// original.
async fn handle_possible_edit(
    event: &OriginalSyncRoomMessageEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
    cache: &RoomEventCache,
) -> Parsed {
    let Some(Relation::Replacement(replacement)) = &event.content.relates_to else {
        return Ok(None);
    };
    let recent = get_most_recent_edit(cache, &replacement.event_id).await?;

    Ok(Some(
        recent
            .and_then(|recent| indexable_from_room_message(&recent, timestamp))
            .map_or(RoomIndexOperation::Noop, |indexable| {
                RoomIndexOperation::Edit(replacement.event_id.clone(), indexable)
            }),
    ))
}

/// Return a [`RoomIndexOperation::Edit`] or [`RoomIndexOperation::Add`]
/// depending on the message.
async fn handle_room_message(
    event: SyncRoomMessageEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
    cache: &RoomEventCache,
) -> Parsed {
    let Some(event) = event.as_original() else { return Ok(None) };

    if let Some(edit) = handle_possible_edit(event, timestamp, cache).await? {
        return Ok(Some(edit));
    }
    let recent = get_most_recent_edit(cache, &event.event_id).await?;

    Ok(recent
        .and_then(|recent| indexable_from_room_message(&recent, timestamp))
        .map(RoomIndexOperation::Add))
}

/// Return a [`RoomIndexOperation`] removing a redacted event from the index, or
/// re-adding the most recent remaining version if an edit was redacted.
async fn handle_room_redaction(
    event: SyncRoomRedactionEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
    cache: &RoomEventCache,
    rules: &RedactionRules,
) -> Parsed {
    let Some(redacted_event_id) = event.redacts(rules) else { return Ok(None) };

    // If the redacted event was a room message edit, re-add the most recent
    // remaining version instead of just removing it.
    if let Some(redacted_event) = cache.find_event(redacted_event_id).await.map_err(unreadable)?
        && let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
            redacted_event,
        ))) = redacted_event.raw().deserialize()
        && let Some(redacted_event) = redacted_event.as_original()
        && let Some(operation) = handle_possible_edit(redacted_event, timestamp, cache).await?
    {
        return Ok(Some(operation));
    }

    // Otherwise remove the redacted event from the index. This covers plain
    // messages, stickers and polls.
    Ok(Some(RoomIndexOperation::Remove(redacted_event_id.to_owned())))
}

/// Return a [`RoomIndexOperation::Add`] indexing a sticker's descriptive text.
fn handle_sticker(
    event: SyncStickerEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
) -> Option<RoomIndexOperation> {
    let event = event.as_original()?;

    Some(RoomIndexOperation::Add(IndexableEvent::new(
        event.event_id.clone(),
        event.event_id.clone(),
        event.sender.clone(),
        timestamp,
        event.content.body.clone(),
    )))
}

/// Return a [`RoomIndexOperation::Add`] indexing an unstable poll's question
/// and answers.
///
/// ponytail: only indexes the initial `New` poll — edits (`Replacement`) and
/// poll ends are ignored. Add edit handling if editing a poll needs to update
/// search results.
fn handle_unstable_poll_start(
    event: SyncUnstablePollStartEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
) -> Option<RoomIndexOperation> {
    let event = event.as_original()?;

    let UnstablePollStartEventContent::New(content) = &event.content else {
        return None;
    };

    let block = &content.poll_start;
    let mut body = block.question.text.clone();
    for answer in block.answers.iter() {
        body.push(' ');
        body.push_str(&answer.text);
    }

    Some(RoomIndexOperation::Add(IndexableEvent::new(
        event.event_id.clone(),
        event.event_id.clone(),
        event.sender.clone(),
        timestamp,
        body,
    )))
}

/// Return a [`RoomIndexOperation::Add`] indexing a stable poll's question and
/// answers.
///
/// ponytail: like [`handle_unstable_poll_start`], edits and poll ends are
/// ignored — only the initial poll is indexed.
fn handle_poll_start(
    event: SyncPollStartEvent,
    timestamp: Option<MilliSecondsSinceUnixEpoch>,
) -> Option<RoomIndexOperation> {
    let event = event.as_original()?;

    // Skip poll edits, matching the unstable poll handling.
    if let Some(Relation::Replacement(_)) = &event.content.relates_to {
        return None;
    }

    let block = &event.content.poll;
    let mut body = block.question.text.find_plain()?.to_owned();
    for answer in block.answers.iter() {
        if let Some(text) = answer.text.find_plain() {
            body.push(' ');
            body.push_str(text);
        }
    }

    Some(RoomIndexOperation::Add(IndexableEvent::new(
        event.event_id.clone(),
        event.event_id.clone(),
        event.sender.clone(),
        timestamp,
        body,
    )))
}

/// Prepare a [`TimelineEvent`] into a [`RoomIndexOperation`] for search
/// indexing.
async fn parse_timeline_event(
    cache: &RoomEventCache,
    event: TimelineEvent,
    redaction_rules: &RedactionRules,
) -> Parsed {
    use ruma::events::AnySyncTimelineEvent;

    if event.kind.is_utd() {
        return Ok(None);
    }

    // The server can make up as many messages as it likes, and the real ones wouldn't be
    // among the first that a search finds. What takes something away counts all the same.
    #[cfg(feature = "post-quantum")]
    let is_made_up = event.encryption_info().is_none();
    #[cfg(not(feature = "post-quantum"))]
    let is_made_up = false;

    let timestamp = event.timestamp();

    Ok(match event.raw().deserialize() {
        // The server can send an event in this form, without its redaction.
        Ok(event) if event.is_redacted() => {
            Some(RoomIndexOperation::Remove(event.event_id().to_owned()))
        }
        Ok(event) => match event {
            AnySyncTimelineEvent::MessageLike(event) => match event {
                AnySyncMessageLikeEvent::RoomRedaction(event) => {
                    handle_room_redaction(event, timestamp, cache, redaction_rules).await?
                }
                _ if is_made_up => None,
                AnySyncMessageLikeEvent::RoomMessage(event) => {
                    handle_room_message(event, timestamp, cache).await?
                }
                AnySyncMessageLikeEvent::Sticker(event) => handle_sticker(event, timestamp),
                AnySyncMessageLikeEvent::PollStart(event) => handle_poll_start(event, timestamp),
                AnySyncMessageLikeEvent::UnstablePollStart(event) => {
                    handle_unstable_poll_start(event, timestamp)
                }
                _ => None,
            },
            AnySyncTimelineEvent::State(_) => None,
        },

        Err(e) => {
            warn!("failed to parse event: {e:?}");
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use matrix_sdk_test::{JoinedRoomBuilder, async_test, event_factory::EventFactory};
    use ruma::{
        event_id, events::room::message::RoomMessageEventContentWithoutRelation, room_id, user_id,
    };

    use crate::test_utils::mocks::MatrixMockServer;

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_search_index_size() {
        use super::SearchIndexStoreKind;

        let dir = tempfile::tempdir().unwrap();
        let mock_server = MatrixMockServer::new().await;
        let client = mock_server
            .client_builder()
            .on_builder(|builder| {
                builder.search_index_store(SearchIndexStoreKind::UnencryptedDirectory(
                    dir.path().join("search"),
                ))
            })
            .build()
            .await;

        // Nothing indexed yet: the directory doesn't even exist.
        assert_eq!(client.get_store_sizes().await.unwrap().search_index, None);

        let room_id = room_id!("!room_id:localhost");
        mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id).add_timeline_event(
                    EventFactory::new()
                        .text_msg("this is a sentence")
                        .room(room_id)
                        .sender(user_id!("@user_id:localhost")),
                ),
            )
            .await;

        // Let the indexer process the event.
        for _ in 0..50 {
            if client.get_store_sizes().await.unwrap().search_index.is_some_and(|size| size > 0) {
                return;
            }
            crate::sleep::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the search index size was never reported");
    }

    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_no_index_is_created_for_nothing() {
        use super::{SearchIndex, SearchIndexStoreKind};

        let dir = tempfile::tempdir().unwrap();
        let search_index = SearchIndex::new(
            Default::default(),
            SearchIndexStoreKind::UnencryptedDirectory(dir.path().to_path_buf()),
        );
        let room_id = room_id!("!room_id:localhost");
        let mut guard = search_index.lock().await;

        // Searching a room that was never indexed finds nothing…
        let result = guard.search("sentence", 10, None, room_id).unwrap();
        assert_eq!(result.total_count, 0);
        assert!(result.events.is_empty());

        // … and so does an empty batch of operations: none creates an index.
        guard.bulk_execute(Vec::new(), room_id).unwrap();

        assert!(!dir.path().join(room_id.as_str()).exists());
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_clear_deletes_the_room_indexes_only() {
        use super::{REINDEX_MARKER, SearchIndexStoreKind};

        let dir = tempfile::tempdir().unwrap();
        let mock_server = MatrixMockServer::new().await;
        let client = mock_server
            .client_builder()
            .on_builder(|builder| {
                builder.search_index_store(SearchIndexStoreKind::UnencryptedDirectory(
                    dir.path().to_path_buf(),
                ))
            })
            .build()
            .await;

        let room_id = room_id!("!room_id:localhost");
        mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id).add_timeline_event(
                    EventFactory::new()
                        .text_msg("this is a sentence")
                        .room(room_id)
                        .sender(user_id!("@user_id:localhost")),
                ),
            )
            .await;

        // Let the indexer open the room index.
        let room_index = dir.path().join(room_id.as_str());
        for _ in 0..50 {
            if room_index.exists() {
                break;
            }
            crate::sleep::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(room_index.exists());

        // Not part of the upstream SDK: once closed, it's opened again for a search.
        let index = client.search_index();
        index.close_now_and_then(std::time::Duration::from_secs(60)).await;
        assert!(!index.lock().await.index_map.is_empty());
        index.close_now_and_then(std::time::Duration::ZERO).await;
        assert!(index.lock().await.index_map.is_empty());
        assert_eq!(
            index.lock().await.search("sentence", 10, None, room_id).unwrap().total_count,
            1
        );

        // The directory can be shared with other data.
        let other_file = dir.path().join("matrix-sdk-crypto.sqlite3");
        std::fs::write(&other_file, b"").unwrap();
        std::fs::write(dir.path().join(REINDEX_MARKER), b"").unwrap();

        client.search_index().clear().await.unwrap();

        assert!(client.search_index().lock().await.index_map.is_empty());
        assert!(!room_index.exists());
        assert!(!dir.path().join(REINDEX_MARKER).exists());
        assert!(other_file.exists());
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_sync_message_is_indexed() {
        let mock_server = MatrixMockServer::new().await;
        let client = mock_server.client_builder().build().await;

        let room_id = room_id!("!room_id:localhost");
        let event_id = event_id!("$event_id:localost");
        let user_id = user_id!("@user_id:localost");

        let event_factory = EventFactory::new();
        let room = mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                    event_factory
                        .text_msg("this is a sentence")
                        .event_id(event_id)
                        .sender(user_id)
                        .into_raw_sync(),
                ]),
            )
            .await;

        let response = room.search("this", 5, None).await.expect("search should have 1 result");

        assert_eq!(response.events.len(), 1, "unexpected numbers of responses: {response:?}");
        assert_eq!(response.events[0].1, event_id, "event id doesn't match: {response:?}");
    }

    /// The server can make up messages that push the real ones out of the results.
    #[cfg(all(feature = "experimental-search", feature = "post-quantum"))]
    #[async_test]
    async fn test_nothing_that_came_without_encryption_is_indexed() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let message = EventFactory::new()
            .text_msg("this is a sentence")
            .sender(user_id!("@user_id:localhost"))
            .into_raw_sync();
        let room_id = room_id!("!room_id:localhost");
        let room = server
            .sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(message))
            .await;
        crate::sleep::sleep(std::time::Duration::from_millis(500)).await;
        assert!(room.search("this", 5, None).await.unwrap().events.is_empty());
    }

    /// The store can't be read for a moment while a message comes, because the
    /// disk is full.
    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_a_message_is_indexed_once_the_store_can_be_read() {
        use matrix_sdk_base::{
            cross_process_lock::CrossProcessLockConfig, event_cache::store::ControlledMemoryStore,
            store::StoreConfig,
        };

        let store = ControlledMemoryStore::new();
        let mock_server = MatrixMockServer::new().await;
        let client = mock_server
            .client_builder()
            .on_builder(|builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::SingleProcess)
                        .event_cache_store(store.clone()),
                )
            })
            .build()
            .await;
        store.fail_finding_relations(true);

        let room_id = room_id!("!room_id:localhost");
        let message = EventFactory::new()
            .text_msg("this is a sentence")
            .sender(user_id!("@user_id:localhost"))
            .into_raw_sync();
        let room = mock_server
            .sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(message))
            .await;
        crate::sleep::sleep(std::time::Duration::from_millis(500)).await;
        store.fail_finding_relations(false);

        for _ in 0..80 {
            if !room.search("this", 5, None).await.unwrap().events.is_empty() {
                return;
            }
            crate::sleep::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the message is never found");
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_sync_media_message_is_indexed() {
        use ruma::owned_mxc_uri;

        let mock_server = MatrixMockServer::new().await;
        let client = mock_server.client_builder().build().await;

        let room_id = room_id!("!room_id:localhost");
        let image_id = event_id!("$image_id:localhost");
        let file_id = event_id!("$file_id:localhost");
        let user_id = user_id!("@user_id:localhost");

        let f = EventFactory::new();
        let room = mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                    f.image("holiday_beach.jpg".to_owned(), owned_mxc_uri!("mxc://localhost/1"))
                        .caption(Some("sunset over the ocean".to_owned()), None)
                        .event_id(image_id)
                        .sender(user_id)
                        .into_raw_sync(),
                    f.image("quarterly_report.pdf".to_owned(), owned_mxc_uri!("mxc://localhost/2"))
                        .event_id(file_id)
                        .sender(user_id)
                        .into_raw_sync(),
                ]),
            )
            .await;

        // The caption is indexed.
        let response = room.search("sunset", 5, None).await.unwrap();
        assert_eq!(response.events.len(), 1, "unexpected results for caption search: {response:?}");
        assert_eq!(response.events[0].1, image_id, "event id doesn't match: {response:?}");

        // The filename is indexed.
        let response = room.search("holiday_beach", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for filename search: {response:?}"
        );
        assert_eq!(response.events[0].1, image_id, "event id doesn't match: {response:?}");

        // A media message without a caption still indexes its filename.
        let response = room.search("quarterly_report", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for filename search: {response:?}"
        );
        assert_eq!(response.events[0].1, file_id, "event id doesn't match: {response:?}");
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_sync_sticker_and_poll_are_indexed() {
        use ruma::{events::room::ImageInfo, owned_mxc_uri};

        let mock_server = MatrixMockServer::new().await;
        let client = mock_server.client_builder().build().await;

        let room_id = room_id!("!room_id:localhost");
        let sticker_id = event_id!("$sticker_id:localhost");
        let poll_id = event_id!("$poll_id:localhost");
        let user_id = user_id!("@user_id:localhost");

        let f = EventFactory::new().room(room_id).sender(user_id);
        let room = mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                    f.sticker(
                        "a waving cat",
                        ImageInfo::new(),
                        owned_mxc_uri!("mxc://localhost/1"),
                    )
                    .event_id(sticker_id)
                    .into_raw_sync(),
                    f.poll_start("fallback", "favourite cheese?", vec!["comté", "gruyère"])
                        .event_id(poll_id)
                        .into_raw_sync(),
                ]),
            )
            .await;

        // The sticker's description is indexed.
        let response = room.search("waving", 5, None).await.unwrap();
        assert_eq!(response.events.len(), 1, "unexpected results for sticker search: {response:?}");
        assert_eq!(response.events[0].1, sticker_id, "event id doesn't match: {response:?}");

        // The poll question is indexed.
        let response = room.search("cheese", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for poll question search: {response:?}"
        );
        assert_eq!(response.events[0].1, poll_id, "event id doesn't match: {response:?}");

        // The poll answers are indexed.
        let response = room.search("gruyère", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for poll answer search: {response:?}"
        );
        assert_eq!(response.events[0].1, poll_id, "event id doesn't match: {response:?}");
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_sync_stable_poll_is_indexed() {
        use ruma::events::{
            message::TextContentBlock,
            poll::start::{PollAnswer, PollAnswers, PollContentBlock, PollStartEventContent},
        };

        let mock_server = MatrixMockServer::new().await;
        let client = mock_server.client_builder().build().await;

        let room_id = room_id!("!room_id:localhost");
        let poll_id = event_id!("$stable_poll_id:localhost");
        let user_id = user_id!("@user_id:localhost");

        let answers: PollAnswers = vec![
            PollAnswer::new("0".to_owned(), TextContentBlock::plain("comté")),
            PollAnswer::new("1".to_owned(), TextContentBlock::plain("gruyère")),
        ]
        .try_into()
        .unwrap();
        let poll = PollContentBlock::new(TextContentBlock::plain("favourite cheese?"), answers);
        let content = PollStartEventContent::new(TextContentBlock::plain("fallback"), poll);

        let f = EventFactory::new().room(room_id).sender(user_id);
        let room = mock_server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_bulk(vec![f.event(content).event_id(poll_id).into_raw_sync()]),
            )
            .await;

        // The poll question is indexed.
        let response = room.search("cheese", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for poll question search: {response:?}"
        );
        assert_eq!(response.events[0].1, poll_id, "event id doesn't match: {response:?}");

        // The poll answers are indexed.
        let response = room.search("gruyère", 5, None).await.unwrap();
        assert_eq!(
            response.events.len(),
            1,
            "unexpected results for poll answer search: {response:?}"
        );
        assert_eq!(response.events[0].1, poll_id, "event id doesn't match: {response:?}");
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_search_index_edit_ordering() {
        let room_id = room_id!("!room_id:localhost");
        let dummy_id = event_id!("$dummy");
        let edit1_id = event_id!("$edit1");
        let edit2_id = event_id!("$edit2");
        let edit3_id = event_id!("$edit3");
        let original_id = event_id!("$original");

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;

        let room = server.sync_joined_room(&client, room_id).await;

        let f = EventFactory::new().room(room_id).sender(user_id!("@user_id:localhost"));

        // Indexable dummy message required because RoomIndex is initialised
        // lazily.
        let dummy = f.text_msg("dummy").event_id(dummy_id);

        let original = f.text_msg("This is a message").event_id(original_id);

        let edit1 = f
            .text_msg("* A new message")
            .edit(original_id, RoomMessageEventContentWithoutRelation::text_plain("A new message"))
            .event_id(edit1_id);

        let edit2 = f
            .text_msg("* An even newer message")
            .edit(
                original_id,
                RoomMessageEventContentWithoutRelation::text_plain("An even newer message"),
            )
            .event_id(edit2_id);

        let edit3 = f
            .text_msg("* The newest message")
            .edit(
                original_id,
                RoomMessageEventContentWithoutRelation::text_plain("The newest message"),
            )
            .event_id(edit3_id);

        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_event(dummy)
                    .add_timeline_event(edit1)
                    .add_timeline_event(edit2),
            )
            .await;

        let results = room.search("message", 3, None).await.unwrap();

        assert_eq!(results.events.len(), 0, "Search should return 0 results, got {results:?}");

        // Adding the original after some pending edits should add the latest
        // edit instead of the original.
        server
            .sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(original))
            .await;

        let results = room.search("message", 3, None).await.unwrap();

        assert_eq!(results.events.len(), 1, "Search should return 1 result, got {results:?}");
        assert_eq!(
            results.events[0].1, edit2_id,
            "Search should return latest edit, got {:?}",
            results.events[0].1
        );

        // Editing the original after it exists and there has been another edit
        // should delete the previous edits and add this one
        server.sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(edit3)).await;

        let results = room.search("message", 3, None).await.unwrap();

        assert_eq!(results.events.len(), 1, "Search should return 1 result, got {results:?}");
        assert_eq!(
            results.events[0].1, edit3_id,
            "Search should return latest edit, got {:?}",
            results.events[0].1
        );
    }

    #[cfg(feature = "experimental-search")]
    #[cfg_attr(feature = "post-quantum", ignore = "only what was encrypted is indexed")]
    #[async_test]
    async fn test_search_index_ignores_cross_sender_edit() {
        let room_id = room_id!("!room_id:localhost");
        let original_id = event_id!("$original");
        let edit_id = event_id!("$edit");

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;

        let room = server.sync_joined_room(&client, room_id).await;

        let f = EventFactory::new().room(room_id);

        let original =
            f.text_msg("original alpha").sender(user_id!("@alice:localhost")).event_id(original_id);

        // An edit from a different user than the original sender is not a valid
        // replacement and must be ignored.
        let malicious_edit = f
            .text_msg("* malicious beta")
            .edit(original_id, RoomMessageEventContentWithoutRelation::text_plain("malicious beta"))
            .sender(user_id!("@bob:localhost"))
            .event_id(edit_id);

        server
            .sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(original))
            .await;

        // The original message is indexed.
        let results = room.search("alpha", 3, None).await.unwrap();
        assert_eq!(results.events.len(), 1, "Original should be indexed, got {results:?}");
        assert_eq!(results.events[0].1, original_id, "unexpected event id: {results:?}");

        server
            .sync_room(&client, JoinedRoomBuilder::new(room_id).add_timeline_event(malicious_edit))
            .await;

        // The forged edit's content must not be indexed.
        let results = room.search("beta", 3, None).await.unwrap();
        assert_eq!(results.events.len(), 0, "Cross-sender edit should be ignored, got {results:?}");

        // The original message stays indexed.
        let results = room.search("alpha", 3, None).await.unwrap();
        assert_eq!(results.events.len(), 1, "Original should stay indexed, got {results:?}");
        assert_eq!(results.events[0].1, original_id, "unexpected event id: {results:?}");
    }
}
