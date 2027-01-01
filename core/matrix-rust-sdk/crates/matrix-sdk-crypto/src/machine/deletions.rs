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
//! reason:  "io.github.orion2809.deletion.2:" || base64(Ed25519 signature) || " " || name || ...
//! signed:  "io.github.orion2809.nacre/deletion/2" || "\n" || user || "\n" || room || "\n" || event
//!          || "\n" || name || ...
//! ```
//!
//! The server gives out the IDs, and it can give another message under the same
//! one to everybody else. So whoever deletes a message also signs which one they
//! had: its name is the session and the index that it was encrypted with, see
//! [`PLACE`](crate::olm::PLACE), which the server sees anyway.
//! Whoever doesn't know it signs as the first version did, with a `1` and without
//! names. The server has all of those that were ever made, and could use one again
//! for a new message. So a message of this version also says inside the
//! encryption that its deletion has to name it.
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

/// The same: and says which message they mean.
pub const NAMED_DELETIONS: &str = "io.github.orion2809.named_deletions";

/// How the reason of a signed deletion begins.
const PROOF: &str = "io.github.orion2809.deletion.2:";
const PROOF_WITHOUT_NAMES: &str = "io.github.orion2809.deletion.1:";
/// A message has more than one if it went out more than once.
const MOST_NAMES: usize = 16;
const LONGEST_NAME: usize = 64;

/// Only the base64 of a session, a colon and a number.
fn is_name(name: &str) -> bool {
    let fits = |byte: u8| byte.is_ascii_alphanumeric() || b"+/:".contains(&byte);
    (1..=LONGEST_NAME).contains(&name.len()) && name.bytes().all(fits)
}

/// Whether the reason of a deletion has the form of a signature, whoever made
/// it. That also limits how long it is.
pub fn has_signature(reason: &str) -> bool {
    signature_in(reason).is_some()
}

/// What the device that checks a deletion has of the message.
#[derive(Clone, Debug, Default)]
pub struct Here {
    /// Its names, see [`names_of`](crate::olm::names_of) and
    /// [`place_of`](crate::olm::place_of). None once the server has emptied it.
    pub names: Vec<String>,
    /// Whether it says that its deletion has to name it, or can't be opened, so
    /// that nobody knows.
    pub has_to_be_named: bool,
}

/// And the names of the message.
fn signature_in(reason: &str) -> Option<(Ed25519Signature, Vec<String>)> {
    let (signature, names) = match reason.strip_prefix(PROOF_WITHOUT_NAMES) {
        Some(signature) => (signature, vec![]),
        None => {
            let mut parts = reason.strip_prefix(PROOF)?.split(' ');
            let signature = parts.next()?;
            let names: Vec<_> = parts.take(MOST_NAMES + 1).map(ToOwned::to_owned).collect();
            let fit = (1..=MOST_NAMES).contains(&names.len()) && names.iter().all(|one| is_name(one));
            (signature, Some(names).filter(|_| fit)?)
        }
    };
    Some((Ed25519Signature::from_base64(signature).ok()?, names))
}

fn statement(user: &UserId, room: &RoomId, event: &EventId, names: &[String]) -> String {
    let version = if names.is_empty() { 1 } else { 2 };
    let mut all =
        format!("io.github.orion2809.nacre/deletion/{version}\n{user}\n{room}\n{event}");
    for name in names {
        all.push('\n');
        all.push_str(name);
    }
    all
}

/// Whether this device has the key to sign deletions. That another device of this
/// user can't yet doesn't count: the server could hide what shows that it can,
/// and then delete whatever is written from now on.
#[cfg(feature = "post-quantum")]
pub(crate) async fn are_signed(store: &Store) -> bool {
    store.private_identity().lock().await.can_sign_devices().await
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
    /// `names` are those of the message that this device has under that ID.
    ///
    /// Nothing if this device isn't approved.
    pub async fn sign_deletion(
        &self,
        room_id: &RoomId,
        event_id: &EventId,
        mut names: Vec<String>,
    ) -> Option<String> {
        names.retain(|name| is_name(name));
        names.truncate(MOST_NAMES);
        let statement = statement(self.user_id(), room_id, event_id, &names);
        let identity = self.inner.user_identity.lock().await;
        let signature = identity.sign_with_self_signing_key(&statement).await?;

        let signature = signature.to_base64();

        Some(match names.is_empty() {
            true => format!("{PROOF_WITHOUT_NAMES}{signature}"),
            false => format!("{PROOF}{signature} {}", names.join(" ")),
        })
    }

    /// Whether the user signed the deletion of this event, going by the reason
    /// that came with it, and by what this device has of it.
    ///
    /// The signature of an identity that isn't the one we knew doesn't count:
    /// the server can make those.
    pub async fn is_deletion_signed(
        &self,
        user_id: &UserId,
        room_id: &RoomId,
        event_id: &EventId,
        here: &Here,
        reason: &str,
    ) -> bool {
        let Some((signature, names)) = signature_in(reason) else { return false };
        let is_it = match &names[..] {
            [] => !here.has_to_be_named,
            _ => here.names.is_empty() || here.names.iter().any(|name| names.contains(name)),
        };
        if !is_it {
            warn!(?event_id, "Somebody deleted another message with the same ID");
            return false;
        }
        let mut identity = self.inner.store.get_user_identity(user_id).await;
        // Only for a moment: whoever asks may have the room's events locked. Deletions wait.
        for wait in [50, 300, 1_500] {
            if !identity.as_ref().is_err_and(|error| error.can_go_well_later()) {
                break;
            }
            matrix_sdk_common::sleep::sleep(std::time::Duration::from_millis(wait)).await;
            identity = self.inner.store.get_user_identity(user_id).await;
        }
        let identity = match identity {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                warn!(?event_id, "Nobody knows yet who deleted a message");
                return false;
            }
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
            warn!(?event_id, "Whoever deleted a message has new keys");
            return false;
        }
        let Some(key) = identity.self_signing_key().get_first_key() else { return false };
        let statement = statement(user_id, room_id, event_id, &names);

        let fits = key.verify(statement.as_bytes(), &signature).is_ok();
        if !fits {
            warn!(?event_id, names = names.len(), "The signature of a deletion doesn't fit");
        }
        fits
    }
}
