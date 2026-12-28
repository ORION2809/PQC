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

//! What the post-quantum mode remembers about Megolm sessions beyond the
//! sessions themselves: which message came as which event.

use ruma::{EventId, RoomId, UserId};
use sha2::{Digest, Sha256};
use vodozemac::base64_encode;

use super::{Result, Store};

/// How many messages of a session are remembered in one place.
const MESSAGES_PER_ENTRY: u32 = 128;
/// One byte for the message's place, and the start of the hash of its event ID.
const RECORD_SIZE: usize = 1 + 16;

/// A key in the store that doesn't say what it is about.
fn key(purpose: &str, parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{purpose}:{}", base64_encode(hash.finalize()))
}

impl Store {
    /// Remember which event a message came as. Returns `false` if it came as
    /// another event before.
    ///
    /// An honest device encrypts one message at each index of a session. The
    /// event ID is the server's word, so without this the server could show
    /// one message several times.
    ///
    /// Someone else who sends a copy under their own name doesn't count,
    /// otherwise they could keep the original from being shown.
    pub(crate) async fn is_first_event_of_message(
        &self,
        room_id: &RoomId,
        session_id: &str,
        message_index: u32,
        sender: &UserId,
        event_id: &EventId,
    ) -> Result<bool> {
        let entry = (message_index / MESSAGES_PER_ENTRY).to_be_bytes();
        let key = key(
            "megolm-messages",
            &[room_id.as_bytes(), session_id.as_bytes(), sender.as_bytes(), &entry],
        );
        let place = (message_index % MESSAGES_PER_ENTRY) as u8;
        let event = Sha256::digest(event_id.as_bytes());

        // Two copies may be decrypted at the same time.
        let _guard = self.inner.remembered_messages_lock.lock().await;
        let mut records = self.get_custom_value(&key).await?.unwrap_or_default();

        if let Some(record) = records.chunks_exact(RECORD_SIZE).find(|record| record[0] == place) {
            return Ok(record[1..] == event[..RECORD_SIZE - 1]);
        }

        records.push(place);
        records.extend_from_slice(&event[..RECORD_SIZE - 1]);
        self.set_custom_value(&key, records).await?;

        Ok(true)
    }
}
