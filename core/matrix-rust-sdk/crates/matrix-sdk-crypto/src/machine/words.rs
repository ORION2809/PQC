// Copyright 2026 The PQC app contributors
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

//! Not part of the upstream SDK: what someone says about a room, signed by their
//! identity.
//!
//! A server says who is in a room and who let them in. The app wants to hear that
//! from the people themselves. What they say isn't secret, so it's signed and not
//! encrypted, and a new device can still check it after years.

use ruma::{RoomId, UserId};
use tracing::warn;

use super::OlmMachine;
use crate::{UserIdentityData, identities::certificate};

impl OlmMachine {
    /// Sign what this user says about a room. Every approved device can.
    ///
    /// Nothing if this device isn't approved.
    pub async fn sign_words(&self, room_id: &RoomId, words: &str) -> Option<String> {
        self.inner.user_identity.lock().await.sign_words(room_id, words).await.ok()
    }

    /// Whether this user said that about the room.
    ///
    /// The signature of an identity that isn't the one we knew doesn't count: the
    /// server can make those. Neither does one without ML-DSA.
    pub async fn are_words_of(
        &self,
        user_id: &UserId,
        room_id: &RoomId,
        words: &str,
        signature: &str,
    ) -> bool {
        let identity = match self.inner.store.get_user_identity(user_id).await {
            Ok(Some(identity)) => identity,
            Ok(None) => return false,
            Err(error) => {
                warn!(?user_id, "Couldn't look up who said something about a room: {error}");
                return false;
            }
        };
        let (is_known, hybrid) = match &identity {
            UserIdentityData::Own(own) => (own.is_verified(), own.hybrid()),
            UserIdentityData::Other(other) => (!other.has_pin_violation(), other.hybrid()),
        };
        let signed_by = certificate::who_signed(
            room_id,
            words,
            signature,
            identity.master_key(),
            identity.self_signing_key(),
        );

        is_known && signed_by.is_some() && signed_by.as_ref() == hybrid.fingerprint()
    }
}
