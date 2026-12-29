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

//! Deletions that prove who asked for them.
//!
//! In Matrix the deletion of an event isn't encrypted, so a server can make one
//! in anybody's name, and everyone's copy of a message goes. The
//! devices may have the only copy, so here a deletion carries a signature of
//! the person's self-signing key, which all of their approved devices have:
//!
//! ```text
//! reason:  "io.github.orion2809.deletion.1:" || base64(Ed25519 signature)
//! signed:  "io.github.orion2809.nacre/deletion/1" || "\n" || user || "\n" || room || "\n" || event
//! ```
//!
//! Each encrypted event says inside the encryption, next to its content, that
//! its deletion will be signed. The server can't take that away. An event
//! without it is from an older app, whose deletions can't be told from the
//! server's.

use ruma::{EventId, RoomId, UserId};
use tracing::warn;
use vodozemac::Ed25519Signature;

use super::OlmMachine;
#[cfg(feature = "post-quantum")]
use crate::store::Store;
use crate::UserIdentityData;

/// Next to the content of an encrypted event: whoever deletes it signs that.
pub const SIGNED_DELETIONS: &str = "io.github.orion2809.signed_deletions";

/// How the reason of a signed deletion begins.
const PROOF: &str = "io.github.orion2809.deletion.1:";

/// Whether the reason of a deletion has the form of a signature, whoever made
/// it. That also limits how long it is.
pub fn has_signature(reason: &str) -> bool {
    signature_in(reason).is_some()
}

fn signature_in(reason: &str) -> Option<Ed25519Signature> {
    Ed25519Signature::from_base64(reason.strip_prefix(PROOF)?).ok()
}

fn statement(user_id: &UserId, room_id: &RoomId, event_id: &EventId) -> String {
    format!("io.github.orion2809.nacre/deletion/1\n{user_id}\n{room_id}\n{event_id}")
}

/// Whether all devices of this user are going to sign deletions: this one has
/// the key, and the approved others show a certificate, which older apps don't.
#[cfg(feature = "post-quantum")]
pub(crate) async fn are_signed(store: &Store) -> bool {
    if !store.private_identity().lock().await.can_sign_devices().await {
        return false;
    }
    let user_id = store.user_id();
    let identity = store.get_user_identity(user_id).await.ok().flatten();
    let Some(own) = identity.as_ref().and_then(|identity| identity.own()) else { return false };
    let Ok(devices) = store.get_user_devices(user_id).await else { return false };

    devices.devices().all(|device| {
        device.device_id() == store.device_id()
            || !own.is_device_signed(&device)
            || device.hybrid().is_some()
    })
}

impl OlmMachine {
    /// Whether the events that we encrypt say that their deletion is signed.
    #[cfg(feature = "post-quantum")]
    pub async fn signs_deletions(&self) -> bool {
        are_signed(&self.inner.store).await
    }

    /// The reason to give when this user deletes an event. It proves that it
    /// was them.
    ///
    /// Nothing if this device isn't approved.
    pub async fn sign_deletion(&self, room_id: &RoomId, event_id: &EventId) -> Option<String> {
        let statement = statement(self.user_id(), room_id, event_id);
        let identity = self.inner.user_identity.lock().await;
        let signature = identity.sign_with_self_signing_key(&statement).await?;

        Some(format!("{PROOF}{}", signature.to_base64()))
    }

    /// Whether the user signed the deletion of this event, going by the reason
    /// that came with it.
    ///
    /// The signature of an identity that isn't the one we knew doesn't count:
    /// the server can make those.
    pub async fn is_deletion_signed(
        &self,
        user_id: &UserId,
        room_id: &RoomId,
        event_id: &EventId,
        reason: &str,
    ) -> bool {
        let Some(signature) = signature_in(reason) else { return false };
        let identity = match self.inner.store.get_user_identity(user_id).await {
            Ok(Some(identity)) => identity,
            Ok(None) => return false,
            Err(error) => {
                warn!(?user_id, "Couldn't look up who deleted a message: {error}");
                return false;
            }
        };
        let is_known = match &identity {
            UserIdentityData::Own(own) => own.is_verified(),
            UserIdentityData::Other(other) => !other.has_pin_violation(),
        };
        if !is_known {
            return false;
        }
        let Some(key) = identity.self_signing_key().get_first_key() else { return false };
        let statement = statement(user_id, room_id, event_id);

        key.verify(statement.as_bytes(), &signature).is_ok()
    }
}
