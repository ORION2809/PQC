// Copyright 2024 The Matrix.org Foundation C.I.C.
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

/// A module for building a [`RoomIndex`]
pub mod builder;
mod words;

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use once_cell::sync::OnceCell;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UInt,
};
use tantivy::{
    DateTime, Index, IndexReader, Order, ReloadPolicy, TantivyDocument, Term,
    collector::{Count, MultiCollector, TopDocs},
    directory::error::OpenDirectoryError,
    merge_policy::LogMergePolicy,
    query::{Query, TermQuery},
    schema::{Field, IndexRecordOption, Value},
};
use tracing::{debug, error, warn};

use crate::{
    OpStamp, TANTIVY_INDEX_MEMORY_BUDGET,
    error::IndexError,
    schema::{MatrixSearchIndexSchema, RoomMessageSchema},
    writer::SearchIndexWriter,
};

/// The result type for a search operation.
#[derive(Debug)]
pub struct SearchResult {
    /// The total count of search results that were found.
    ///
    /// Might be bigger than the length of [`SearchResult::events`] as the
    /// search is paginated.
    pub total_count: usize,

    /// A list of search results.
    ///
    /// Each entry contains the timestamp and the ID of the event that matched
    /// the search query, newest first. The list may be incomplete because the
    /// search results are paginated; use [`SearchResult::total_count`] to
    /// determine the total number of matching results.
    pub events: Vec<(MilliSecondsSinceUnixEpoch, OwnedEventId)>,
}

/// The subset of an event's data required to index it and later retrieve it.
///
/// Produced by the matrix-sdk layer, which knows how to extract searchable text
/// from each event type. This crate stays agnostic to Matrix event content.
#[derive(Clone)]
pub struct IndexableEvent {
    /// The event's own id (primary key).
    pub(crate) event_id: OwnedEventId,
    /// The id used as the deletion key: the original event id for edits,
    /// otherwise the event's own id.
    pub(crate) original_event_id: OwnedEventId,
    /// The sender of the event.
    pub(crate) sender: OwnedUserId,
    /// The origin server timestamp of the event.
    ///
    /// Please use the `matrix_sdk_common::TimelineEvent::timestamp` as much as
    /// possible as it protects against malformed `origin_server_ts`. At worst,
    /// use the `matrix_sdk_common::serde_helpers::extract_timestamp` function.
    pub(crate) timestamp: Option<MilliSecondsSinceUnixEpoch>,
    /// The text to index for this event.
    pub(crate) body: String,
}

impl fmt::Debug for IndexableEvent {
    /// Don't log bodies
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexableEvent")
            .field("event_id", &self.event_id)
            .field("original_event_id", &self.original_event_id)
            .field("sender", &self.sender)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Maximum value for the timestamp to not overflow when converted to
/// nanoseconds by Tantivy. See [`IndexableEvent::new`] to learn more.
const MAX_MILLISECONDS: u64 = (i64::MAX / 1_000_000).cast_unsigned();

impl IndexableEvent {
    /// Not part of the upstream SDK: the original event's id for an edit, and
    /// the event's own id otherwise.
    pub fn original_event_id(&self) -> &EventId {
        &self.original_event_id
    }

    /// Create a new [`IndexableEvent`].
    pub fn new(
        event_id: OwnedEventId,
        original_event_id: OwnedEventId,
        sender: OwnedUserId,
        mut timestamp: Option<MilliSecondsSinceUnixEpoch>,
        body: String,
    ) -> Self {
        // Tantivy will transform the number of milliseconds to nanoseconds by
        // multiplying by 1_000_000 ([1]). If the number of milliseconds is too
        // big, the multiplication will overflow.
        //
        // To avoid this panic, we cap the number of milliseconds to a maximum
        // value.
        //
        // [1]: https://github.com/quickwit-oss/tantivy/blob/31ca1a8ba290b425f871d2e2384592045ec01b8d/common/src/datetime.rs#L62-L67
        if let Some(timestamp) = &mut timestamp {
            *timestamp = MilliSecondsSinceUnixEpoch(
                timestamp.get().min(UInt::new_saturating(MAX_MILLISECONDS)),
            );
        }

        Self { event_id, original_event_id, sender, timestamp, body }
    }
}

/// A struct to represent the operations on a [`RoomIndex`]
#[derive(Debug, Clone)]
pub enum RoomIndexOperation {
    /// Add this event to the index.
    Add(IndexableEvent),
    /// Remove all documents in the index where
    /// `MatrixSearchIndexSchema::deletion_key()` matches this event id.
    Remove(OwnedEventId),
    /// Replace all documents in the index where
    /// `MatrixSearchIndexSchema::deletion_key()` matches this event id with the
    /// new event.
    Edit(OwnedEventId, IndexableEvent),
    /// Do nothing.
    Noop,
}

/// A struct that holds all data pertaining to a particular room's message
/// index.
pub struct RoomIndex {
    index: Index,
    schema: RoomMessageSchema,
    room_id: OwnedRoomId,
    /// Events added but not yet committed, mapping each document's primary key
    /// (event id) to its deletion key (original event id). The deletion key is
    /// needed so that a [`RoomIndex::remove`] in the same uncommitted batch,
    /// which deletes by that key, can reconcile these entries too.
    uncommitted_adds: HashMap<OwnedEventId, OwnedEventId>,
    uncommitted_removes: HashSet<OwnedEventId>,
    /// Cached [`IndexReader`].
    ///
    /// It is costly to create one, so let's keep it in memory when needed; see
    /// [`RoomIndex::reader`] to learn more.
    reader: OnceCell<IndexReader>,
    /// Not part of the upstream SDK: an older one couldn't be opened, and this one
    /// stands in its place. The file says so until all is in it again.
    incomplete: Option<Incomplete>,
}

/// See [`RoomIndex::take_began_anew`].
struct Incomplete {
    mark: std::path::PathBuf,
    told: bool,
}

impl fmt::Debug for RoomIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomIndex")
            .field("schema", &self.schema)
            .field("room_id", &self.room_id)
            .finish()
    }
}

/// Finds documents by an ID, which isn't something that a person types.
fn with_id(field: Field, id: &EventId) -> TermQuery {
    TermQuery::new(Term::from_field_text(field, id.as_str()), IndexRecordOption::Basic)
}

impl RoomIndex {
    pub(crate) fn new_with(index: Index, schema: RoomMessageSchema, room_id: &RoomId) -> RoomIndex {
        words::prepare(&index);
        Self {
            index,
            schema,
            room_id: room_id.to_owned(),
            uncommitted_adds: HashMap::new(),
            uncommitted_removes: HashSet::new(),
            reader: OnceCell::new(),
            incomplete: None,
        }
    }

    /// Not part of the upstream SDK: whether [`Self::take_began_anew`] has
    /// something to say.
    pub fn has_begun_anew(&self) -> bool {
        self.incomplete.as_ref().is_some_and(|one| !one.told)
    }

    /// Not part of the upstream SDK: whether an older index couldn't be opened, so
    /// that all older events are missing in this one. Says it once.
    pub fn take_began_anew(&mut self) -> bool {
        self.incomplete.as_mut().is_some_and(|one| !std::mem::replace(&mut one.told, true))
    }

    /// Not part of the upstream SDK: whether something about it is only known in
    /// memory, so that it has to stay open.
    pub fn has_to_stay(&self) -> bool {
        self.incomplete.is_some()
            || !self.uncommitted_adds.is_empty()
            || !self.uncommitted_removes.is_empty()
    }

    /// Not part of the upstream SDK: all of the room's events are in it again.
    pub fn is_whole_again(&mut self) {
        if let Some(Incomplete { mark, .. }) = self.incomplete.take()
            && let Err(err) = std::fs::remove_file(&mark)
        {
            warn!("Couldn't note that a search index is whole again: {err}");
        }
    }

    /// Get a [`SearchIndexWriter`] for this index.
    ///
    /// Every commit creates a segment, and opening an index opens every file of
    /// every segment, which dominates the cost of opening many room indexes.
    /// Merge as soon as there are two segments of the same layer, so a room
    /// index usually stays at a single segment.
    fn writer(&self) -> Result<SearchIndexWriter, IndexError> {
        self.writer_that_keeps(f32::MIN_POSITIVE)
    }

    /// The share of deleted messages that a segment may have.
    fn writer_that_keeps(&self, deleted: f32) -> Result<SearchIndexWriter, IndexError> {
        let writer = self.index.writer(TANTIVY_INDEX_MEMORY_BUDGET)?;

        let mut merge_policy = LogMergePolicy::default();
        merge_policy.set_min_num_segments(2);
        // Not part of the upstream SDK. By default all segments of up to 10,000
        // messages are of the same layer, so each new message was merged with all of
        // them: in a long chat megabytes were decrypted, put together and written for
        // one word.
        merge_policy.set_min_layer_size(256);
        // A deleted message stays in its segment until that is merged. In a chat
        // where nobody writes any more, that would be for ever.
        merge_policy.set_del_docs_ratio_before_merge(deleted);
        writer.set_merge_policy(Box::new(merge_policy));

        Ok(SearchIndexWriter::new(writer, self.schema.clone()))
    }

    /// Get or create the cached [`IndexReader`] for this index.
    ///
    /// The reload policy is [`ReloadPolicy::Manual`]: we are the only writer of
    /// this index, and every commit goes through
    /// [`RoomIndex::commit_and_reload`], which reloads explicitly. Tantivy's
    /// default policy would instead spawn one meta file watcher thread per
    /// index, i.e. one per room, and panics if that thread cannot be spawned.
    fn reader(&self) -> Result<&IndexReader, IndexError> {
        self.reader.get_or_try_init(|| {
            Ok(self.index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?)
        })
    }

    /// Do the costly part of opening this index ahead of the first search, i.e.
    /// opening all its segments.
    pub fn warm_up(&self) -> Result<(), IndexError> {
        self.reader().map(|_| ())
    }

    /// Remove what is left of deleted messages, from before every deletion did
    /// that, or because the app was closed too early.
    pub fn clean(&mut self) -> Result<(), IndexError> {
        if self.index.searchable_segment_metas()?.iter().any(|one| one.num_deleted_docs() > 0) {
            let mut writer = self.writer()?;
            self.commit(&mut writer)?;
            writer.wait_merging_threads()?;
            self.reader()?.reload()?;
        }
        Ok(())
    }

    /// Commit added events to [`RoomIndex`]. The changes are not reflected in
    /// the search results until the serchers are reloaded.
    ///
    /// Use [`RoomIndex::commit_and_reload`] for this purpose.
    fn commit(&mut self, writer: &mut SearchIndexWriter) -> Result<OpStamp, IndexError> {
        let last_commit_opstamp = writer.commit()?; // TODO: This is blocking. Handle it.
        self.uncommitted_adds.clear();
        self.uncommitted_removes.clear();
        Ok(last_commit_opstamp)
    }

    /// Commit added events to [`RoomIndex`] and update searchers so that they
    /// reflect the state of the last `.commit()`.
    ///
    /// Every commit should be rapidly reflected on your `IndexReader` and you
    /// should not need to call `reload()` at all.
    ///
    /// This automatic reload can take 10s of milliseconds to kick in however,
    /// and in unit tests it can be nice to deterministically force the reload
    /// of searchers.
    fn commit_and_reload(&mut self, writer: &mut SearchIndexWriter) -> Result<OpStamp, IndexError> {
        debug!(
            "RoomIndex: committing and reloading: uncommitted: {:?}, {:?}",
            self.uncommitted_adds, self.uncommitted_removes
        );
        let last_commit_opstamp = self.commit(writer)?;
        self.reader()?.reload()?;
        Ok(last_commit_opstamp)
    }

    /// Search the [`RoomIndex`] for messages that hold every word of the query, or
    /// a word that starts with it. The query is what a person typed, so no sign
    /// in it has a special meaning. Returns a list of results with
    /// a maximum given length. If `pagination_offset` is set then the results
    /// will start there, i.e.
    ///
    /// if `max_number_of_results = 3` and `pagination_offset = 10` (and there
    /// are a surplus of results) then this will return results `11, 12, 13`
    pub fn search(
        &self,
        query: &str,
        max_number_of_results: usize,
        pagination_offset: Option<usize>,
    ) -> Result<SearchResult, IndexError> {
        let Some(query) = words::query(&self.index, &self.schema.default_search_fields(), query)?
        else {
            return Ok(SearchResult { total_count: 0, events: Vec::new() });
        };
        self.find(&*query, max_number_of_results, pagination_offset)
    }

    fn find(
        &self,
        query: &dyn Query,
        max_number_of_results: usize,
        pagination_offset: Option<usize>,
    ) -> Result<SearchResult, IndexError> {
        let searcher = self.reader()?.searcher();

        let offset = pagination_offset.unwrap_or(0);

        let top_docs = TopDocs::with_limit(max_number_of_results)
            .and_offset(offset)
            .order_by_fast_field::<DateTime>("date", Order::Desc);

        let mut multi = MultiCollector::new();
        let count_handle = multi.add_collector(Count);
        let top_docs_handle = multi.add_collector(top_docs);

        let mut results = searcher.search(query, &multi)?;
        let mut ret: Vec<(MilliSecondsSinceUnixEpoch, OwnedEventId)> = Vec::new();
        let pk = self.schema.primary_key();

        let result_count = count_handle.extract(&mut results);

        for (date, doc_address) in top_docs_handle.extract(&mut results) {
            // Timestamps are indexed from a `MilliSecondsSinceUnixEpoch`, so
            // they are never negative.
            let timestamp = MilliSecondsSinceUnixEpoch(UInt::new_saturating(
                date.map_or(0, DateTime::into_timestamp_millis).cast_unsigned(),
            ));
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address)?;
            match retrieved_doc.get_first(pk).and_then(|maybe_value| maybe_value.as_str()) {
                Some(value) => match OwnedEventId::try_from(value) {
                    Ok(event_id) => ret.push((timestamp, event_id)),
                    Err(err) => error!("error while parsing event_id from search result: {err:?}"),
                },
                _ => error!("unexpected value type while searching documents"),
            }
        }

        Ok(SearchResult { total_count: result_count, events: ret })
    }

    fn events_to_be_removed(&self, event_id: &EventId) -> Result<Vec<OwnedEventId>, IndexError> {
        Ok(self
            .find(&with_id(self.schema.deletion_key(), event_id), 10000, None)?
            .events
            .into_iter()
            .map(|(_, id)| id)
            .collect())
    }

    fn add(
        &mut self,
        writer: &mut SearchIndexWriter,
        event: IndexableEvent,
    ) -> Result<(), IndexError> {
        if !self.contains(&event.event_id)? {
            writer.add(self.schema.make_doc(event.clone())?)?;
        }
        self.uncommitted_removes.remove(&event.event_id);
        self.uncommitted_adds.insert(event.event_id, event.original_event_id);
        Ok(())
    }

    fn remove(
        &mut self,
        writer: &mut SearchIndexWriter,
        event_id: OwnedEventId,
    ) -> Result<(), IndexError> {
        let events = self.events_to_be_removed(&event_id)?;

        writer.remove(&event_id);

        // Committed documents matching the deletion key.
        for event in events.into_iter() {
            self.uncommitted_adds.remove(&event);
            self.uncommitted_removes.insert(event);
        }

        // Uncommitted documents added in this same batch also get deleted by
        // the term above, so reconcile them too. Otherwise `contains` would
        // still report them as present and a subsequent re-add (e.g. from an
        // edit) would be wrongly skipped, leaving the document deleted.
        let uncommitted: Vec<_> = self
            .uncommitted_adds
            .iter()
            .filter(|(_, deletion_key)| **deletion_key == event_id)
            .map(|(primary_key, _)| primary_key.clone())
            .collect();
        for event in uncommitted {
            self.uncommitted_adds.remove(&event);
            self.uncommitted_removes.insert(event);
        }

        Ok(())
    }

    fn execute_impl(
        &mut self,
        writer: &mut SearchIndexWriter,
        operation: &RoomIndexOperation,
    ) -> Result<(), IndexError> {
        debug!("INDEX: executing {operation:?}");
        match operation.clone() {
            RoomIndexOperation::Add(event) => {
                self.add(writer, event)?;
            }
            RoomIndexOperation::Remove(event_id) => {
                self.remove(writer, event_id)?;
            }
            RoomIndexOperation::Edit(remove_event_id, event) => {
                self.remove(writer, remove_event_id)?;
                self.add(writer, event)?;
            }
            RoomIndexOperation::Noop => {}
        }
        Ok(())
    }

    /// Execute [`RoomIndexOperation`] with retry
    fn execute_with_retry(
        &mut self,
        writer: &mut SearchIndexWriter,
        operation: &RoomIndexOperation,
        retries: usize,
    ) -> Result<(), IndexError> {
        let mut num_tries = 0;

        while let Err(err) = self.execute_impl(writer, operation) {
            if num_tries == retries {
                return Err(err);
            }
            match err {
                // Retry
                IndexError::TantivyError(_)
                | IndexError::IndexSchemaError(_)
                | IndexError::IndexWriteError(_)
                | IndexError::IO(_) => {
                    num_tries += 1;
                }
                IndexError::OpenDirectoryError(ref e) => match e {
                    // Retry
                    OpenDirectoryError::IoError { io_error: _, directory_path: _ } => {
                        num_tries += 1;
                    }
                    // Bubble
                    OpenDirectoryError::DoesNotExist(_)
                    | OpenDirectoryError::FailedToCreateTempDir(_)
                    | OpenDirectoryError::NotADirectory(_) => return Err(err),
                },
                // Bubble
                IndexError::QueryParserError(_) => return Err(err),
                // Ignore
                IndexError::CannotIndexRedactedMessage
                | IndexError::EmptyMessage
                | IndexError::MessageTypeNotSupported => break,
            }
            debug!("Failed to execute operation in room index (try {num_tries}): {err}");
        }
        Ok(())
    }

    /// Execute [`RoomIndexOperation`]
    ///
    /// If an error occurs, retry 5 times if possible.
    ///
    /// This which will add/remove/edit an event in the index based on the
    /// operation.
    ///
    /// Prefer [`RoomIndex::bulk_execute`] for multiple operations.
    pub fn execute(&mut self, operation: RoomIndexOperation) -> Result<(), IndexError> {
        self.bulk_execute(vec![operation])
    }

    /// Bulk execute [`RoomIndexOperation`]s
    ///
    /// If an error occurs in the batch it retries 5 times if possible.
    ///
    /// This which will add/remove/edit an events in the index based on the
    /// operations.
    ///
    /// Waits for background merge threads to prevent racing with subsequent
    /// calls.
    pub fn bulk_execute(&mut self, operations: Vec<RoomIndexOperation>) -> Result<(), IndexError> {
        let result = self.bulk_execute_impl(operations);

        if result.is_err() {
            // What wasn't committed went with the writer. If we went on believing
            // that it's there, the next try would skip it, and no search would ever
            // find it.
            self.uncommitted_adds.clear();
            self.uncommitted_removes.clear();
        }

        result
    }

    fn bulk_execute_impl(&mut self, operations: Vec<RoomIndexOperation>) -> Result<(), IndexError> {
        let mut writer = self.writer()?;

        for operation in &operations {
            self.execute_with_retry(&mut writer, operation, 5)?;
        }

        self.commit_and_reload(&mut writer)?;
        // Otherwise a merge would be given up.
        writer.wait_merging_threads()?;

        Ok(())
    }

    fn contains(&self, event_id: &EventId) -> Result<bool, IndexError> {
        let results = self.find(&with_id(self.schema.primary_key(), event_id), 1, None)?;

        Ok(!self.uncommitted_removes.contains(event_id)
            && (!results.events.is_empty() || self.uncommitted_adds.contains_key(event_id)))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        error::Error,
        io,
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use matrix_sdk_test::event_factory::EventFactory;
    use ruma::{
        EventId, event_id,
        events::{
            AnySyncMessageLikeEvent,
            room::message::{
                MessageType, OriginalSyncRoomMessageEvent, Relation,
                RoomMessageEventContentWithoutRelation,
            },
        },
        room_id, user_id,
    };
    use tantivy::{
        Directory,
        directory::{
            FileHandle, RamDirectory, WatchCallback, WatchHandle, WritePtr,
            error::{DeleteError, OpenReadError, OpenWriteError},
        },
    };

    use super::{
        Index, IndexableEvent, MAX_MILLISECONDS, MilliSecondsSinceUnixEpoch, RoomIndex,
        RoomIndexOperation, RoomMessageSchema, UInt, builder::RoomIndexBuilder,
    };
    use crate::{error::IndexError, schema::MatrixSearchIndexSchema};

    /// Build an [`IndexableEvent`] from a text room message (tests only handle
    /// text).
    fn to_indexable(event: &OriginalSyncRoomMessageEvent) -> IndexableEvent {
        let MessageType::Text(content) = &event.content.msgtype else {
            panic!("test helper only supports text messages")
        };
        let original_event_id = match &event.content.relates_to {
            Some(Relation::Replacement(replacement)) => replacement.event_id.clone(),
            _ => event.event_id.clone(),
        };

        IndexableEvent::new(
            event.event_id.clone(),
            original_event_id,
            event.sender.clone(),
            Some(event.origin_server_ts),
            content.body.clone(),
        )
    }

    /// Helper function to add a regular message to the index
    ///
    /// # Panic
    ///
    /// Panics when event is not an [`OriginalSyncRoomMessageEvent`] with no
    /// relations.
    fn index_message(
        index: &mut RoomIndex,
        event: AnySyncMessageLikeEvent,
    ) -> Result<(), IndexError> {
        if let AnySyncMessageLikeEvent::RoomMessage(ev) = event
            && let Some(ev) = ev.as_original()
            && ev.content.relates_to.is_none()
        {
            return index.execute(RoomIndexOperation::Add(to_indexable(ev)));
        }
        panic!("Event was not a relationless OriginalSyncRoomMessageEvent.")
    }

    /// Helper function to remove events to the index
    fn index_remove(index: &mut RoomIndex, event_id: &EventId) -> Result<(), IndexError> {
        index.execute(RoomIndexOperation::Remove(event_id.to_owned()))
    }

    /// Helper function to edit events in index
    ///
    /// Edit event with `event_id` into new [`OriginalSyncRoomMessageEvent`]
    fn index_edit(
        index: &mut RoomIndex,
        event_id: &EventId,
        new: OriginalSyncRoomMessageEvent,
    ) -> Result<(), IndexError> {
        index.execute(RoomIndexOperation::Edit(event_id.to_owned(), to_indexable(&new)))
    }

    #[test]
    fn test_add_event() {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event = EventFactory::new()
            .text_msg("event message")
            .event_id(event_id!("$event_id:localhost"))
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event).expect("failed to add event");
    }

    /// A directory on a disk that is full now and then.
    #[derive(Clone, Debug, Default)]
    struct FullDisk {
        inner: RamDirectory,
        full: Arc<AtomicBool>,
    }

    impl Directory for FullDisk {
        fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
            self.inner.get_file_handle(path)
        }

        fn delete(&self, path: &Path) -> Result<(), DeleteError> {
            self.inner.delete(path)
        }

        fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
            self.inner.exists(path)
        }

        fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
            self.inner.open_write(path)
        }

        fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
            self.inner.atomic_read(path)
        }

        fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
            if self.full.load(Ordering::SeqCst) {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            self.inner.atomic_write(path, data)
        }

        fn sync_directory(&self) -> io::Result<()> {
            self.inner.sync_directory()
        }

        fn watch(&self, callback: WatchCallback) -> tantivy::Result<WatchHandle> {
            self.inner.watch(callback)
        }
    }

    /// The caller tries again what couldn't be written.
    #[test]
    fn test_a_batch_that_was_not_written_is_written_the_next_time() {
        let disk = FullDisk::default();
        let schema = RoomMessageSchema::new();
        let index =
            Index::create(disk.clone(), schema.as_tantivy_schema(), Default::default()).unwrap();
        let mut index = RoomIndex::new_with(index, schema, room_id!("!r"));
        let add = RoomIndexOperation::Add(IndexableEvent::new(
            event_id!("$ev").to_owned(),
            event_id!("$ev").to_owned(),
            user_id!("@mnt_io:matrix.org").to_owned(),
            None,
            "body".to_owned(),
        ));

        disk.full.store(true, Ordering::SeqCst);
        index.bulk_execute(vec![add.clone()]).unwrap_err();
        assert!(!index.contains(event_id!("$ev")).unwrap());
        disk.full.store(false, Ordering::SeqCst);

        index.bulk_execute(vec![add]).unwrap();
        assert_eq!(index.search("body", 10, None).unwrap().events.len(), 1);
    }

    #[test]
    fn test_encrypted_index_is_recreated_with_another_key() {
        let tmpdir = tempfile::tempdir().unwrap();
        let room_id = room_id!("!r");
        let add = RoomIndexOperation::Add(IndexableEvent::new(
            event_id!("$ev").to_owned(),
            event_id!("$ev").to_owned(),
            user_id!("@mnt_io:matrix.org").to_owned(),
            None,
            "body".to_owned(),
        ));

        let mut index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id)
            .encrypted("key")
            .build()
            .unwrap();
        index.execute(add).unwrap();
        assert_eq!(index.search("body", 10, None).unwrap().events.len(), 1);
        drop(index);

        // The index can't be decrypted with another key, so it's
        // recreated, empty. Its name comes from the key, too.
        let place = |key| tmpdir.path().join(super::builder::directory_name(room_id, Some(key)));
        std::fs::rename(place("key"), place("another key")).unwrap();
        let index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id)
            .encrypted("another key")
            .build()
            .unwrap();
        assert!(index.search("body", 10, None).unwrap().events.is_empty());
        drop(index);

        // Until everything is in it again, each start says once that something is missing.
        let open = || {
            RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id)
                .encrypted("another key")
                .build()
                .unwrap()
        };
        let mut index = open();
        assert!(index.take_began_anew());
        assert!(!index.take_began_anew());
        index.is_whole_again();
        drop(index);
        assert!(!open().take_began_anew());
    }

    #[test]
    fn test_commits_are_merged_into_a_single_segment() {
        let tmpdir = tempfile::tempdir().unwrap();
        let mut index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id!("!r"))
            .unencrypted()
            .build()
            .unwrap();

        for nth in 0..10 {
            let event_id = EventId::parse(format!("$ev{nth}")).unwrap();
            index
                .bulk_execute(vec![RoomIndexOperation::Add(IndexableEvent::new(
                    event_id.clone(),
                    event_id,
                    user_id!("@mnt_io:matrix.org").to_owned(),
                    None,
                    "body".to_owned(),
                ))])
                .unwrap();
        }

        assert_eq!(index.index.searchable_segment_ids().unwrap().len(), 1);
        assert_eq!(index.search("body", 100, None).unwrap().events.len(), 10);
    }

    #[test]
    fn test_a_new_message_leaves_a_long_chat_as_it_is() {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();
        let add = |id: String| {
            let event_id = EventId::parse(format!("${id}:localhost")).unwrap();
            RoomIndexOperation::Add(IndexableEvent::new(
                event_id.clone(),
                event_id,
                user_id!("@user_id:localhost").to_owned(),
                None,
                format!("word{id}"),
            ))
        };
        index.bulk_execute((0..2000).map(|at| add(format!("old{at}"))).collect()).unwrap();
        // What several threads wrote at once comes together first.
        for at in 0..3 {
            index.execute(add(format!("first{at}"))).unwrap();
        }
        let long = |index: &RoomIndex| -> Vec<_> {
            let all = index.index.searchable_segment_metas().unwrap();
            // The new ones don't pile up, since each has files of its own.
            assert!(all.len() < 5, "{}", all.len());
            // Up to about 430 messages count as few, see `min_layer_size`.
            all.iter().filter(|one| one.num_docs() > 600).map(|one| one.id()).collect()
        };
        let mut last = long(&index);
        assert!(!last.is_empty());
        // How the threads shared the old ones is chance, so a part or two may still be put
        // together with another. But not again with each message.
        let mut changes = 0;
        for at in 0..100 {
            index.execute(add(format!("new{at}"))).unwrap();
            let now = long(&index);
            changes += usize::from(now != last);
            last = now;
        }
        assert!(changes < 5, "the long ones were written {changes} times");
        assert_eq!(index.search("wordnew99", 5, None).unwrap().events.len(), 1);
    }

    #[test]
    fn test_add_event_with_no_timestamp() {
        let mut index = RoomIndexBuilder::new_in_memory(room_id!("!r")).build();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event_id!("$ev").to_owned(),
                event_id!("$ev").to_owned(),
                user_id!("@mnt_io:matrix.org").to_owned(),
                None,
                "body".to_owned(),
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_add_event_with_raw_malformed_timestamp_must_not_panic() {
        let mut index = RoomIndexBuilder::new_in_memory(room_id!("!r")).build();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event_id!("$ev").to_owned(),
                event_id!("$ev").to_owned(),
                user_id!("@mnt_io:matrix.org").to_owned(),
                Some(MilliSecondsSinceUnixEpoch(UInt::new(151393755000000).unwrap())),
                "body".to_owned(),
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_add_event_with_malformed_timestamp_must_not_panic() {
        let room_id = room_id!("!r");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let body = "body".to_owned();
        let event = EventFactory::new()
            .server_ts(151393755000000)
            .text_msg(body.clone())
            .event_id(event_id!("$ev"))
            .room(room_id)
            .sender(user_id!("@mnt_io:matrix.org"))
            .into_event();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event.event_id().unwrap().to_owned(),
                event.event_id().unwrap().to_owned(),
                event.sender().unwrap(),
                event.timestamp(),
                body,
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_indexable_event_timestamp_is_capped() {
        let event_id = event_id!("$ev").to_owned();
        let sender = user_id!("@mnt_io:matrix.org").to_owned();
        let body = "body".to_owned();

        // Not capped.
        let event = IndexableEvent::new(
            event_id.clone(),
            event_id.clone(),
            sender.clone(),
            Some(MilliSecondsSinceUnixEpoch(UInt::new(MAX_MILLISECONDS).unwrap())),
            body.clone(),
        );
        assert_eq!(event.timestamp.unwrap().get(), UInt::new(MAX_MILLISECONDS).unwrap());

        // Capped!
        let event = IndexableEvent::new(
            event_id.clone(),
            event_id,
            sender,
            Some(MilliSecondsSinceUnixEpoch(UInt::new(MAX_MILLISECONDS + 42).unwrap())),
            body,
        );
        assert_eq!(event.timestamp.unwrap().get(), UInt::new(MAX_MILLISECONDS).unwrap());
    }

    #[test]
    fn test_search_populated_index() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id_1 = event_id!("$event_id_1:localhost");
        let event_id_2 = event_id!("$event_id_2:localhost");
        let event_id_3 = event_id!("$event_id_3:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        index_message(
            &mut index,
            f.text_msg("This is a sentence")
                .event_id(event_id_1)
                .into_any_sync_message_like_event(),
        )?;

        index_message(
            &mut index,
            f.text_msg("All new words").event_id(event_id_2).into_any_sync_message_like_event(),
        )?;

        index_message(
            &mut index,
            f.text_msg("A similar sentence")
                .event_id(event_id_3)
                .into_any_sync_message_like_event(),
        )?;

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");
        let result: HashSet<_> = result.events.iter().map(|(_, id)| id).collect();

        let true_value = [event_id_1.to_owned(), event_id_3.to_owned()];
        let true_value: HashSet<_> = true_value.iter().collect();

        assert_eq!(result, true_value, "search result not correct: {result:?}");

        Ok(())
    }

    /// Not part of the upstream SDK, see words.rs.
    #[test]
    fn test_search_finds_what_people_type() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();
        let f = EventFactory::new().room(room_id).sender(user_id!("@user_id:localhost"));
        let long = "x".repeat(100);
        let texts = [
            "The garden gate (north) is open",
            "See you at the station: 7:30",
            "Tomás has the key",
            "ఆపరేషన్‌కుసంబంధించినవివరాలు రేపు",
            "明天下午三点在图书馆门口见面好吗我会带上那本书",
            &long,
            "Ещё İstanbul’da çay, cafe\u{301} ve Αθήνα 🎉👍🏽",
            "نلتقي غدًا في المكتبة، إن شاء الله",
            "明天用Zoom开会，我2027年去",
            // As a Mac writes the names of files, and as everybody else does.
            "\u{418}\u{306}од.pdf \u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}.docx カ\u{3099}イト\u{3099}.pdf",
            "чай 회의 バス",
            // “Friend, bring water” has the end of the word in the next one.
            "यार, पानी लाओ",
            "बहुत प्यार, क्या बात है",
            "alarm ⏰ ‼️ 1️⃣",
            // “Large” and “home”, once with a letter and its dot as one character, once as two.
            "\u{92C}\u{95C}\u{93E} \u{9AC}\u{9BE}\u{9A1}\u{9BC}\u{9BF}",
            "明天用Teams开会讲PPT和iPad都可以",
            "We don’t know it’s done today",
            "done today, sent mail",
            "ذهبنا إلى البيت والمدرسة",
            "הלכנו לבית הספר",
        ];
        let ids: Vec<_> = (0..texts.len())
            .map(|n| ruma::OwnedEventId::try_from(format!("$event_{n}:localhost")).unwrap())
            .collect();
        for (text, id) in texts.iter().zip(&ids) {
            index_message(
                &mut index,
                f.text_msg(*text).event_id(id).into_any_sync_message_like_event(),
            )?;
        }
        let found = |typed: &str| -> Vec<usize> {
            let result = index.search(typed, 10, None).expect("a search never fails");
            let mut found: Vec<_> = result
                .events
                .iter()
                .map(|(_, id)| ids.iter().position(|one| one == id).unwrap())
                .collect();
            found.sort_unstable();
            found
        };
        // The start of a word is enough, and every word has to be there.
        assert_eq!(found("gard"), [0]);
        assert_eq!(found("the key"), [2]);
        assert_eq!(found("STATION see"), [1]);
        // Letters without spaces in front of a word, or in it, don't hide it.
        assert_eq!(found("zoom"), [8]);
        assert_eq!(found("2027"), [8]);
        assert_eq!(found("oom"), [0usize; 0]);
        for typed in ["йод", "\u{438}\u{306}од", "한글", "ガイド", "カ\u{3099}イト\u{3099}"] {
            assert_eq!(found(typed), [9], "{typed}");
        }
        for typed in ["чай", "ча\u{438}\u{306}", "회의", "バス", "ハ\u{3099}ス"] {
            assert_eq!(found(typed), [10], "{typed}");
        }
        // Signs have no meaning.
        for typed in [
            "(north",
            "gate (",
            "\"garden",
            "+gate",
            "gate AND",
            "station:",
            "7:30",
            "[garden TO",
            "gate^",
            "-gate",
        ] {
            let wanted: &[usize] = match typed {
                "station:" | "7:30" => &[1],
                "gate AND" | "[garden TO" => &[],
                _ => &[0],
            };
            assert_eq!(found(typed), wanted, "{typed}");
        }
        // With and without accents, and in scripts with long words or without spaces.
        assert_eq!(found("tomas"), [2]);
        assert_eq!(found("Tomás"), [2]);
        assert_eq!(found("రేపు"), [3]);
        assert_eq!(found("ఆపరేషన్"), [3]);
        assert_eq!(found("图书馆"), [4]);
        assert_eq!(found(&long), [5]);
        for typed in ["еще", "ещё", "istanbul", "İstanbul", "café", "cafe", "αθηνα", "Αθήνα", "🎉", "👍", "👍🏿"]
        {
            assert_eq!(found(typed), [6], "{typed}");
        }
        for typed in ["غدا", "غدًا", "المكتبه", "ان شاء"] {
            assert_eq!(found(typed), [7], "{typed}");
        }
        assert_eq!(found("🙂"), Vec::<usize>::new());
        // A sign that joins two letters doesn't end a word.
        assert_eq!(found("यार"), [11]);
        for typed in ["प्यार", "प्या", "क्या"] {
            assert_eq!(found(typed), [12], "{typed}");
        }
        assert_eq!(found("सम्बन्ध"), Vec::<usize>::new());
        for typed in ["⏰", "‼️", "‼", "1"] {
            assert_eq!(found(typed), [13], "{typed}");
        }
        for typed in ["\u{92C}\u{95C}\u{93E}", "\u{92C}\u{921}\u{93C}\u{93E}"] {
            assert_eq!(found(typed), [14], "{typed}");
        }
        for typed in ["\u{9AC}\u{9BE}\u{9DC}\u{9BF}", "\u{9AC}\u{9BE}\u{9A1}\u{9BC}\u{9BF}"] {
            assert_eq!(found(typed), [14], "{typed}");
        }
        // Each of the words between letters that are written without spaces.
        for typed in ["teams", "ppt", "ipad"] {
            assert_eq!(found(typed), [15], "{typed}");
        }
        assert_eq!(found("pad"), Vec::<usize>::new());
        // Both parts of a word with an apostrophe are whole.
        for typed in ["don't", "don’t", "it's"] {
            assert_eq!(found(typed), [16], "{typed}");
        }
        assert_eq!(found("don to"), [16, 17]);
        // The article and other short words are written onto the next one.
        for typed in ["بيت", "البيت", "مدرسة", "المدرسة"] {
            assert_eq!(found(typed), [18], "{typed}");
        }
        for typed in ["בית", "ספר"] {
            assert_eq!(found(typed), [19], "{typed}");
        }
        Ok(())
    }

    /// Not part of the upstream SDK, see words.rs.
    #[test]
    fn test_search_finds_numbers_however_they_are_written() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();
        let f = EventFactory::new().room(room_id).sender(user_id!("@user_id:localhost"));
        let texts = [
            "Call +919876543210 today",
            "or 98765 43210, or (0170) 123-4567",
            "किराया १५०० रुपये",
            "٠٥٠١٢٣٤٥٦٧",
            "1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16",
            "کیک",
            "from 2026-01-15 on",
        ];
        let ids: Vec<_> = (0..texts.len())
            .map(|n| ruma::OwnedEventId::try_from(format!("$event_{n}:localhost")).unwrap())
            .collect();
        for (text, id) in texts.iter().zip(&ids) {
            let message = f.text_msg(*text).event_id(id).into_any_sync_message_like_event();
            index_message(&mut index, message)?;
        }
        let found = |typed: &str| -> Vec<usize> {
            let result = index.search(typed, 10, None).expect("a search never fails");
            let place = |id: &ruma::OwnedEventId| ids.iter().position(|one| one == id).unwrap();
            let mut found: Vec<_> = result.events.iter().map(|(_, id)| place(id)).collect();
            found.sort_unstable();
            found
        };
        for typed in ["9876543210", "98765 43210", "+91 98765-43210", "098765 43210", "९८७६५४३२१०"] {
            assert_eq!(found(typed), [0, 1], "{typed}");
        }
        assert_eq!(found("call 98765 43210"), [0]);
        assert_eq!(found("+49 170 1234567"), [1]);
        assert_eq!(found("98765"), [1]);
        assert_eq!(found("1500"), [2]);
        assert_eq!(found("0501234567"), [3]);
        assert_eq!(found("12 13"), [4]);
        assert_eq!(found("كيك"), [5]);
        assert_eq!(found("2026-01"), [6]);
        // As long as it gets, in scripts with long letters.
        for letter in ["తె", "明", "ก"] {
            found(&letter.repeat(70));
        }
        Ok(())
    }

    #[test]
    fn test_search_empty_index() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let index = RoomIndexBuilder::new_in_memory(room_id).build();

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");

        assert!(result.events.is_empty(), "search result not empty: {result:?}");

        Ok(())
    }

    #[test]
    fn test_index_contains_false() {
        let room_id = room_id!("!room_id:localhost");
        let index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");

        assert!(!index.contains(event_id).unwrap(), "Index should not contain event");
    }

    #[test]
    fn test_index_contains_true() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let event = EventFactory::new()
            .text_msg("This is a sentence")
            .event_id(event_id)
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event)?;

        assert!(index.contains(event_id).unwrap(), "Index should contain event");

        Ok(())
    }

    #[test]
    fn test_index_add_idempotency() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let event = EventFactory::new()
            .text_msg("This is a sentence")
            .event_id(event_id)
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event.clone())?;

        assert!(index.contains(event_id).unwrap(), "Index should contain event");

        // indexing again should do nothing
        index_message(&mut index, event)?;

        assert!(index.contains(event_id).unwrap(), "Index should still contain event");

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");

        assert_eq!(result.events.len(), 1, "Index should have ignored second indexing");

        Ok(())
    }

    #[test]
    fn test_remove_event() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let event =
            f.text_msg("This is a sentence").event_id(event_id).into_any_sync_message_like_event();

        index_message(&mut index, event)?;

        assert!(index.contains(event_id).unwrap(), "Index should contain event");

        index_remove(&mut index, event_id)?;

        assert!(!index.contains(event_id).unwrap(), "Index should not contain event");

        Ok(())
    }

    #[test]
    fn test_nothing_of_a_removed_event_stays_on_disk() {
        let folder = tempfile::tempdir().unwrap();
        let mut index = RoomIndexBuilder::new_on_disk(folder.path().to_owned(), room_id!("!r"))
            .unencrypted()
            .build()
            .unwrap();
        let event = |id: &str, body: &str| {
            let id = EventId::parse(id).unwrap();
            let sender = user_id!("@mnt_io:matrix.org").to_owned();
            IndexableEvent::new(id.clone(), id, sender, None, body.to_owned())
        };
        // No marks for what is deleted, and no files of a segment that was merged.
        let is_clean = |index: &RoomIndex| {
            let segments = index.index.searchable_segment_metas().unwrap();
            let names: Vec<_> = segments.iter().map(|one| one.id().uuid_string()).collect();
            let files = std::fs::read_dir(folder.path()).unwrap().flat_map(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    std::fs::read_dir(path).unwrap().map(|one| one.unwrap().path()).collect()
                } else {
                    vec![path]
                }
            });
            segments.iter().all(|one| one.num_deleted_docs() == 0)
                && files
                    .map(|file| file.file_name().unwrap().to_string_lossy().into_owned())
                    .filter(|name| name.contains('.') && name.len() > 32 && !name.starts_with('.'))
                    .all(|name| names.iter().any(|one| name.starts_with(one)))
        };

        let all = ["$1", "$2", "$3"].map(|id| {
            RoomIndexOperation::Add(event(id, if id == "$3" { "lighthouse" } else { "harbour" }))
        });
        index.bulk_execute(all.to_vec()).unwrap();

        // Nobody writes in this chat any more.
        index.execute(RoomIndexOperation::Remove(EventId::parse("$3").unwrap())).unwrap();
        assert!(is_clean(&index));
        assert!(index.search("lighthouse", 10, None).unwrap().events.is_empty());

        let edit = RoomIndexOperation::Edit(EventId::parse("$2").unwrap(), event("$4", "pier"));
        index.bulk_execute(vec![edit]).unwrap();
        assert_eq!(index.search("harbour", 10, None).unwrap().events.len(), 1);
        assert_eq!(index.search("pier", 10, None).unwrap().events.len(), 1);
        assert!(is_clean(&index));

        // An earlier version left something.
        let mut writer = index.writer_that_keeps(1.0).unwrap();
        writer.remove(event_id!("$4"));
        writer.commit().unwrap();
        writer.wait_merging_threads().unwrap();
        assert!(!is_clean(&index));
        index.clean().unwrap();
        assert!(is_clean(&index));
        assert!(index.search("pier", 10, None).unwrap().events.is_empty());
    }

    #[test]
    fn test_edit_removes_old_and_adds_new_event() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let old_event_id = event_id!("$old_event_id:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let old_event = f
            .text_msg("This is a sentence")
            .event_id(old_event_id)
            .into_any_sync_message_like_event();

        index_message(&mut index, old_event)?;

        assert!(index.contains(old_event_id).unwrap(), "Index should contain event");

        let new_event_id = event_id!("$new_event_id:localhost");
        let edit = f
            .text_msg("This is a brand new sentence!")
            .edit(
                old_event_id,
                RoomMessageEventContentWithoutRelation::text_plain("This is a brand new sentence!"),
            )
            .event_id(new_event_id)
            .into_original_sync_room_message_event();

        index_edit(&mut index, old_event_id, edit)?;

        assert!(!index.contains(old_event_id).unwrap(), "Index should not contain old event");
        assert!(index.contains(new_event_id).unwrap(), "Index should contain edited event");

        Ok(())
    }

    #[test]
    fn test_bulk_add_then_edit_same_event_keeps_it_indexed() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let original_id = event_id!("$original:localhost");
        let edit_id = event_id!("$edit:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let edit = f
            .text_msg("* brand new sentence")
            .edit(
                original_id,
                RoomMessageEventContentWithoutRelation::text_plain("brand new sentence"),
            )
            .event_id(edit_id)
            .into_original_sync_room_message_event();
        let edit = to_indexable(&edit);

        // An original and its edit arriving in the same batch produce an `Add`
        // and an `Edit` of the same document. The `Edit`'s removal must not
        // drop the document added earlier in the same uncommitted batch.
        index.bulk_execute(vec![
            RoomIndexOperation::Add(edit.clone()),
            RoomIndexOperation::Edit(original_id.to_owned(), edit),
        ])?;

        assert!(index.contains(edit_id).unwrap(), "Edited document should be indexed");

        let result = index.search("sentence", 10, None)?;
        assert_eq!(result.total_count, 1, "Search should return the total count of results it got");
        assert_eq!(
            result.events.len(),
            1,
            "Search should find the edited document, got {result:?}"
        );
        assert_eq!(result.events[0].1, edit_id, "unexpected event id: {result:?}");

        Ok(())
    }
}
