// Copyright 2026 The Matrix.org Foundation C.I.C.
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

use std::collections::{HashMap, HashSet};

use matrix_sdk_base::{
    deserialized_responses::TimelineEventKind,
    event_cache::{
        Event, Gap,
        store::{DEFAULT_CHUNK_CAPACITY, EventCacheStoreError, EventCacheStoreLockGuard},
    },
    executor::spawn,
    linked_chunk::{
        ChunkIdentifier, ChunkMetadata, LinkedChunkId, OwnedLinkedChunkId, Position, Update,
    },
};
use ruma::{EventId, RoomId, events::relation::RelationType, serde::Raw};
use tracing::{error, trace};

use super::{
    EventCacheError, Result,
    caches::{
        EventLocation, event_linked_chunk::EventLinkedChunk, room::RoomEventCacheLinkedChunkUpdate,
    },
};
use crate::event_cache::caches::room::LinkedChunkUpdateSender;

/// Load a linked chunk's full metadata, making sure the chunks are correct
/// according to their links.
///
/// Returns `None` if there's no such linked chunk in the store, or an error if
/// the linked chunk is malformed.
pub(super) async fn load_linked_chunk_metadata(
    store_guard: &EventCacheStoreLockGuard,
    linked_chunk_id: LinkedChunkId<'_>,
) -> Result<Option<Vec<ChunkMetadata>>> {
    let mut all_chunks = store_guard
        .load_all_chunks_metadata(linked_chunk_id)
        .await
        .map_err(EventCacheError::from)?;

    if all_chunks.is_empty() {
        // There are no chunks, so there's nothing to do.
        return Ok(None);
    }

    // Transform the vector into a hashmap, for quick lookup of the
    // predecessors.
    let chunk_map: HashMap<_, _> = all_chunks.iter().map(|meta| (meta.identifier, meta)).collect();

    // Find a last chunk.
    let mut iter = all_chunks.iter().filter(|meta| meta.next.is_none());
    let Some(last) = iter.next() else {
        return Err(EventCacheError::InvalidLinkedChunkMetadata {
            details: "no last chunk found".to_owned(),
        });
    };

    // There must at most one last chunk.
    if let Some(other_last) = iter.next() {
        return Err(EventCacheError::InvalidLinkedChunkMetadata {
            details: format!(
                "chunks {} and {} both claim to be last chunks",
                last.identifier.index(),
                other_last.identifier.index()
            ),
        });
    }

    // Rewind the chain back to the first chunk, and do some checks at the same
    // time.
    let mut seen = HashSet::new();
    let mut current = last;
    loop {
        // If we've already seen this chunk, there's a cycle somewhere.
        if !seen.insert(current.identifier) {
            return Err(EventCacheError::InvalidLinkedChunkMetadata {
                details: format!(
                    "cycle detected in linked chunk at {}",
                    current.identifier.index()
                ),
            });
        }

        let Some(prev_id) = current.previous else {
            // If there's no previous chunk, we're done.
            if seen.len() != all_chunks.len() {
                return Err(EventCacheError::InvalidLinkedChunkMetadata {
                    details: format!(
                        "linked chunk likely has multiple components: {} chunks seen through the chain of predecessors, but {} expected",
                        seen.len(),
                        all_chunks.len()
                    ),
                });
            }
            break;
        };

        // If the previous chunk is not in the map, then it's unknown and
        // missing.
        let Some(pred_meta) = chunk_map.get(&prev_id) else {
            return Err(EventCacheError::InvalidLinkedChunkMetadata {
                details: format!(
                    "missing predecessor {} chunk for {}",
                    prev_id.index(),
                    current.identifier.index()
                ),
            });
        };

        // If the previous chunk isn't connected to the next, then the link is
        // invalid.
        if pred_meta.next != Some(current.identifier) {
            return Err(EventCacheError::InvalidLinkedChunkMetadata {
                details: format!(
                    "chunk {}'s next ({:?}) doesn't match the current chunk ({})",
                    pred_meta.identifier.index(),
                    pred_meta.next.map(|chunk_id| chunk_id.index()),
                    current.identifier.index()
                ),
            });
        }

        current = *pred_meta;
    }

    // At this point, `current` is the identifier of the first chunk.
    //
    // Reorder the resulting vector, by going through the chain of `next` links,
    // and swapping items into their final position.
    //
    // Invariant in this loop: all items in [0..i[ are in their final, correct
    // position.
    let mut current = current.identifier;

    for i in 0..all_chunks.len() {
        // Find the target metadata.
        let j = all_chunks
            .iter()
            .rev()
            .position(|meta| meta.identifier == current)
            .map(|j| all_chunks.len() - 1 - j)
            .expect("the target chunk must be present in the metadata");

        if i != j {
            all_chunks.swap(i, j);
        }

        if let Some(next) = all_chunks[i].next {
            current = next;
        }
    }

    Ok(Some(all_chunks))
}

/// Propagate linked chunk updates to the store and to the linked chunk update
/// observers.
pub(super) async fn send_updates_to_store(
    store: &EventCacheStoreLockGuard,
    linked_chunk_id: OwnedLinkedChunkId,
    linked_chunk_update_sender: &LinkedChunkUpdateSender,
    mut updates: Vec<Update<Event, Gap>>,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }

    // Strip relations from updates which insert or replace items.
    //
    // The reason we're doing this, is that consumers of the event cache might
    // look into bundled relations, and assume they're up to date. If we were to
    // keep the relations in the events, when storing them, then it could be
    // that they become outdated (as soon as a new relation comes over sync), so
    // we'd need to update the bundled relations in this case, which would have
    // a non-negligible cost, as we'd need to look up related events for each
    // forwarded to a listener.
    //
    // As a result, we choose to strip bundled relations from events when we
    // forward them to the store, and consumers have to explicitly ask for
    // relations.
    for update in updates.iter_mut() {
        match update {
            Update::PushItems { items, .. } => strip_relations_from_events(items),
            Update::ReplaceItem { item, .. } => strip_relations_from_event(item),
            // Other update kinds don't involve adding new events.
            Update::NewItemsChunk { .. }
            | Update::NewGapChunk { .. }
            | Update::RemoveChunk(_)
            | Update::RemoveItem { .. }
            | Update::DetachLastItems { .. }
            | Update::StartReattachItems
            | Update::EndReattachItems
            | Update::Clear => {}
        }
    }

    // Spawn a task to make sure that all the changes are effectively forwarded
    // to the store, even if the call to this method gets aborted.
    //
    // The store cross-process locking involves an actual mutex, which ensures
    // that storing updates happens in the expected order.

    #[cfg(feature = "experimental-search")]
    let room_with_news = match &linked_chunk_id {
        OwnedLinkedChunkId::Room(room_id)
            if updates.iter().any(|update| match update {
                Update::PushItems { items, .. } => !items.is_empty(),
                Update::ReplaceItem { .. } => true,
                _ => false,
            }) =>
        {
            let events = updates.iter().flat_map(|update| match update {
                Update::PushItems { items, .. } => items.as_slice(),
                Update::ReplaceItem { item, .. } => std::slice::from_ref(item),
                _ => &[],
            });
            let events = events.filter_map(|event| Some(event.event_id()?.to_owned())).collect();
            linked_chunk_update_sender.will_store(room_id, Some(events)).await;
            Some(room_id.clone())
        }
        _ => None,
    };

    let store = store.clone();
    let cloned_updates = updates.clone();
    let cloned_linked_chunk_id = linked_chunk_id.clone();

    let stored = spawn(async move {
        trace!(updates = ?cloned_updates, "sending linked chunk updates to the store");

        store.handle_linked_chunk_updates(cloned_linked_chunk_id.as_ref(), cloned_updates).await?;
        trace!("linked chunk updates applied");

        Result::Ok(())
    })
    .await
    .expect("joining failed");

    if let Err(error) = stored {
        #[cfg(feature = "experimental-search")]
        if let Some(room_id) = room_with_news {
            linked_chunk_update_sender.stored_nothing(&room_id).await;
        }
        return Err(error);
    }

    // Forward that the store got updated to observers.
    linked_chunk_update_sender.send(RoomEventCacheLinkedChunkUpdate { linked_chunk_id, updates });

    Ok(())
}

/// Not part of the upstream SDK: start again from what the store holds.
///
/// To be called after [`send_updates_to_store`] has failed, on a full disk for
/// example. The changes are in memory already, and all later ones would build
/// on something that the store doesn't know, so that none of them could ever be
/// stored. What is lost here comes again, because the sync that brought it
/// failed as well.
pub(super) async fn go_back_to_what_is_stored(
    store: &EventCacheStoreLockGuard,
    linked_chunk_id: LinkedChunkId<'_>,
    event_linked_chunk: &mut EventLinkedChunk,
) {
    let stored = async {
        let metadata = load_linked_chunk_metadata(store, linked_chunk_id).await?;
        let (last_chunk, chunk_identifier_generator) =
            store.load_last_chunk(linked_chunk_id).await?;
        event_linked_chunk.shrink_to_last_reloaded_chunk(
            last_chunk,
            chunk_identifier_generator,
            metadata,
        )?;
        Result::Ok(())
    };

    if let Err(error) = stored.await {
        // Nothing of it is in memory then. It's still stored, and read again later.
        error!(?linked_chunk_id, %error, "Couldn't go back to the stored events");

        if let Err(error) = repair_order(store, linked_chunk_id, error).await {
            error!(?linked_chunk_id, %error, "The stored events stay as they are");
        }
        event_linked_chunk.reset();
        let _ = event_linked_chunk.store_updates().take();
    }
}

/// Not part of the upstream SDK: what to do when a room's stored events couldn't
/// be read. Returns the error, unless their order is broken and could be made
/// again. Then they can be read now.
///
/// Upstream throws all of them away after any error, because the server has them.
/// This app's server keeps messages for 30 days, so older ones would be gone for
/// good, and a single read that failed on a busy disk would be enough.
pub(super) async fn repair_order(
    store: &EventCacheStoreLockGuard,
    linked_chunk_id: LinkedChunkId<'_>,
    error: EventCacheError,
) -> Result<()> {
    let is_broken = matches!(
        error,
        EventCacheError::InvalidLinkedChunkMetadata { .. }
            | EventCacheError::LinkedChunkLoader(_)
            | EventCacheError::Storage(EventCacheStoreError::InvalidData { .. })
    );
    if !is_broken {
        return Err(error);
    }

    // The events themselves are stored apart from their order.
    let mut events = store.get_room_events(linked_chunk_id.room_id(), None, None).await?;
    events.retain(|event| event.event_id().is_some());
    events.sort_by_key(|event| event.timestamp());
    error!(?linked_chunk_id, %error, events = events.len(), "Putting the stored events in order again");

    let mut updates = vec![Update::Clear];
    let mut previous = None;
    for (number, events) in events.chunks(DEFAULT_CHUNK_CAPACITY).enumerate() {
        let new = ChunkIdentifier::new(number as u64);
        updates.push(Update::NewItemsChunk { previous, new, next: None });
        updates.push(Update::PushItems { at: Position::new(new, 0), items: events.to_vec() });
        previous = Some(new);
    }
    Ok(store.handle_linked_chunk_updates(linked_chunk_id, updates).await?)
}

/// Strips the bundled relations from a collection of events.
fn strip_relations_from_events(items: &mut [Event]) {
    for ev in items.iter_mut() {
        strip_relations_from_event(ev);
    }
}

/// Strips the bundled relations from an event, if they were present.
fn strip_relations_from_event(ev: &mut Event) {
    match &mut ev.kind {
        TimelineEventKind::Decrypted(decrypted) => {
            // Remove all information about encryption info for the bundled
            // events.
            decrypted.unsigned_encryption_info = None;

            // Remove the `unsigned`/`m.relations` field, if needs be.
            strip_relations_if_present(&mut decrypted.event);
        }

        TimelineEventKind::UnableToDecrypt { event, .. }
        | TimelineEventKind::PlainText { event } => {
            strip_relations_if_present(event);
        }
    }
}

/// Removes the bundled relations from an event, if they were present.
///
/// Only replaces the present if it contained bundled relations.
fn strip_relations_if_present<T>(event: &mut Raw<T>) {
    // We're going to get rid of the `unsigned`/`m.relations` field, if it's
    // present. Use a closure that returns an option so we can quickly
    // short-circuit.
    let mut closure = || -> Option<()> {
        let mut val: serde_json::Value = event.deserialize_as().ok()?;
        let unsigned = val.get_mut("unsigned")?;
        let unsigned_obj = unsigned.as_object_mut()?;
        if unsigned_obj.remove("m.relations").is_some() {
            *event = Raw::new(&val).ok()?.cast_unchecked();
        }
        None
    };
    let _ = closure();
}

/// Find a single event, first in-memory, then in-store.
pub async fn find_event(
    event_id: &EventId,
    room_id: &RoomId,
    event_linked_chunk: &EventLinkedChunk,
    store: &EventCacheStoreLockGuard,
) -> Result<Option<(EventLocation, Event)>> {
    // There are supposedly fewer events loaded in memory than in the store.
    // Let's start by looking up in the `EventLinkedChunk`.
    for (position, event) in event_linked_chunk.revents() {
        if event.event_id() == Some(event_id) {
            return Ok(Some((EventLocation::Memory(position), event.clone())));
        }
    }

    Ok(store.find_event(room_id, event_id).await?.map(|event| (EventLocation::Store, event)))
}

/// Find an event and all its relations in the persisted storage.
///
/// This goes straight to the database, as a simplification; we don't expect to
/// need to have to look up in memory events, or that all the related events are
/// actually loaded.
///
/// The related events are sorted like this:
///
/// - events saved out-of-band with `save_events` (if this method exists on the
///   cache calling this function) will be located at the beginning of the
///   array.
/// - events present in the linked chunk (be it in memory or in the database)
///   will be sorted according to their ordering in the linked chunk.
pub async fn find_event_with_relations(
    event_id: &EventId,
    room_id: &RoomId,
    filters: Option<Vec<RelationType>>,
    event_linked_chunk: &EventLinkedChunk,
    store: &EventCacheStoreLockGuard,
) -> Result<Option<(Event, Vec<Event>)>> {
    // First, hit storage to get the target event and its related events.
    let found = store.find_event(room_id, event_id).await?;

    let Some(target) = found else {
        // We haven't found the event: return early.
        return Ok(None);
    };

    // Then, find the transitive closure of all the related events.
    let related =
        find_event_relations(event_id, room_id, filters, event_linked_chunk, store).await?;

    Ok(Some((target, related)))
}

/// Find all relations for an event in the persisted storage.
///
/// This goes straight to the database, as a simplification; we don't expect to
/// need to have to look up in memory events, or that all the related events are
/// actually loaded.
///
/// The related events are sorted like this:
///
/// - events saved out-of-band with `save_events` (if this method exists on the
///   cache calling this function) will be located at the beginning of the
///   array.
/// - events present in the linked chunk (be it in memory or in the database)
///   will be sorted according to their ordering in the linked chunk.
pub async fn find_event_relations(
    event_id: &EventId,
    room_id: &RoomId,
    filters: Option<Vec<RelationType>>,
    event_linked_chunk: &EventLinkedChunk,
    store: &EventCacheStoreLockGuard,
) -> Result<Vec<Event>> {
    // Initialize the stack with all the related events, to find the transitive
    // closure of all the related events.
    let mut related = store.find_event_relations(room_id, event_id, filters.as_deref()).await?;

    // Not as in the upstream SDK: an edit of an edit counts nowhere, and to look
    // for some would take one more query for each of maybe thousands.
    if filters.as_deref() == Some(&[RelationType::Replacement]) {
        return Ok(in_order(related, event_linked_chunk));
    }

    let mut stack = related
        .iter()
        .filter_map(|(event, _pos)| event.event_id().map(ToOwned::to_owned))
        .collect::<Vec<_>>();

    // Also keep track of already seen events, in case there's a loop in the
    // relation graph.
    let mut already_seen = HashSet::new();
    already_seen.insert(event_id.to_owned());

    let mut num_iters = 1;

    // Find the related event for each previously-related event.
    while let Some(event_id) = stack.pop() {
        if !already_seen.insert(event_id.clone()) {
            // Skip events we've already seen.
            continue;
        }

        let other_related =
            store.find_event_relations(room_id, &event_id, filters.as_deref()).await?;

        stack.extend(
            other_related
                .iter()
                .filter_map(|(event, _pos)| event.event_id().map(ToOwned::to_owned)),
        );
        related.extend(other_related);

        num_iters += 1;
    }

    trace!(num_related = %related.len(), num_iters, "computed transitive closure of related events");

    Ok(in_order(related, event_linked_chunk))
}

/// Not part of the upstream SDK: an event, and its latest edits. Of more than
/// [`MOST_EDITS`] only that many: a person can change one message ten thousand
/// times, and whoever looks at all of them for each new one never gets done.
#[cfg(feature = "experimental-search")]
pub async fn find_event_with_latest_edits(
    event_id: &EventId,
    room_id: &RoomId,
    event_linked_chunk: &EventLinkedChunk,
    store: &EventCacheStoreLockGuard,
) -> Result<Option<(Event, Vec<Event>)>> {
    let Some(target) = store.find_event(room_id, event_id).await? else {
        return Ok(None);
    };
    let filter = [RelationType::Replacement];
    // Anybody can say that they changed it, and the server can make that up. If all
    // of the latest are like that, the right ones can be behind them.
    for most in [MOST_EDITS, 10 * MOST_EDITS] {
        let edits = store.find_latest_event_relations(room_id, event_id, &filter, most).await?;
        let is_theirs = |(edit, _): &(Event, _)| {
            edit.sender() == target.sender()
                && (target.encryption_info().is_none() || edit.encryption_info().is_some())
        };
        if edits.len() < most || edits.iter().any(is_theirs) {
            return Ok(Some((target, in_order(edits, event_linked_chunk))));
        }
    }
    // Nobody can say what it says now. What the search has of it stays.
    Ok(None)
}

#[cfg(feature = "experimental-search")]
const MOST_EDITS: usize = 100;

fn in_order(
    mut related: Vec<(Event, Option<Position>)>,
    event_linked_chunk: &EventLinkedChunk,
) -> Vec<Event> {
    // Sort the results by their positions in the linked chunk, if available.
    //
    // If an event doesn't have a known position, it goes to the start of the
    // array.
    related.sort_by(|(_, lhs), (_, rhs)| {
        use std::cmp::Ordering;

        match (lhs, rhs) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(lhs), Some(rhs)) => {
                let lhs = event_linked_chunk.event_order(*lhs);
                let rhs = event_linked_chunk.event_order(*rhs);

                // The events should have a definite position, but in the case
                // they don't, still consider that not having a position means
                // you'll end at the start of the array.
                match (lhs, rhs) {
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(lhs), Some(rhs)) => lhs.cmp(&rhs),
                }
            }
        }
    });

    // Keep only the events, not their positions.
    related.into_iter().map(|(event, _pos)| event).collect()
}
