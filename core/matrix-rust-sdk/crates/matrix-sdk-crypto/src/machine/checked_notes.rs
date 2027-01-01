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

//! Notes about whose identity we have seen, accepted or compared, for all
//! devices of the user.
//!
//! In Matrix "I checked this person" is an Ed25519 signature on their master
//! key, and a server throws away any other signature there. So next to it, and
//! in addition to it, there's a note in the account's data:
//!
//! ```text
//! type:    "io.github.orion2809.checked." || hex(HMAC-SHA-256(name key, user ID), first 16 bytes)
//! content: { "nonce", "ciphertext" } of XChaCha20-Poly1305, with the type as associated data
//! keys:    HKDF-SHA-256(salt = none, ikm = seed of the user-signing key,
//!                       info = "io.github.orion2809.nacre/checked/1/" || "name" or "seal")
//! ```
//!
//! Only the user's own approved devices have the seed. The server can hold a
//! note back or show an older one, but it can't make one.

use std::collections::{BTreeMap, BTreeSet};

use chacha20poly1305::{
    KeyInit as _, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::Rng;
use ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId, UInt, UserId, serde::Raw};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use tracing::{info, warn};
use vodozemac::{base64_decode, base64_encode};
use zeroize::Zeroizing;

use super::OlmMachine;
use crate::{
    OtherUserIdentityData, UserIdentityData,
    identities::certificate::{Fingerprint, HybridIdentity, Note, Told},
    store::{
        Result as StoreResult,
        types::{Changes, IdentityChanges},
    },
};

/// How the types of all these notes begin.
pub const CHECKED_NOTE_PREFIX: &str = "io.github.orion2809.checked.";

const KEY_INFO: &str = "io.github.orion2809.nacre/checked/1/";

/// All notes are of the same length, so that it doesn't tell what's in them.
const PAD_TO: usize = 1024;

#[derive(Serialize, Deserialize)]
struct SealedNote {
    nonce: String,
    ciphertext: String,
}

/// The keys for the notes of one account.
pub(super) struct NoteKeys {
    name: Zeroizing<[u8; 32]>,
    seal: Zeroizing<[u8; 32]>,
}

impl NoteKeys {
    pub(super) fn new(user_signing_seed: &str) -> Option<Self> {
        let seed = Zeroizing::new(base64_decode(user_signing_seed).ok()?);
        let derive = |purpose: &str| {
            let mut key = Zeroizing::new([0; 32]);
            Hkdf::<Sha256>::new(None, &seed)
                .expand_multi_info(&[KEY_INFO.as_bytes(), purpose.as_bytes()], &mut *key)
                .expect("32 bytes are a valid length for HKDF-SHA-256");
            key
        };

        Some(Self { name: derive("name"), seal: derive("seal") })
    }

    /// The type of the event with the note about this person.
    pub(super) fn event_type(&self, user: &UserId) -> String {
        let hash = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&*self.name)
            .expect("HMAC takes keys of any length")
            .chain_update(user.as_bytes())
            .finalize()
            .into_bytes();
        let name: String = hash[..16].iter().map(|byte| format!("{byte:02x}")).collect();

        format!("{CHECKED_NOTE_PREFIX}{name}")
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.seal).into())
    }

    pub(super) fn seal(&self, note: &Note) -> StoreResult<Raw<Value>> {
        let mut plaintext = serde_json::to_vec(note)?;
        // JSON allows spaces at the end.
        plaintext.resize(plaintext.len().next_multiple_of(PAD_TO), b' ');

        let mut nonce = [0; 24];
        rand::rng().fill_bytes(&mut nonce);
        let aad = self.event_type(&note.user);
        let ciphertext = self
            .cipher()
            .encrypt(&XNonce::from(nonce), Payload { msg: &plaintext, aad: aad.as_bytes() })
            .expect("A note is never too long to encrypt");

        Ok(Raw::new(&json!(SealedNote {
            nonce: base64_encode(nonce),
            ciphertext: base64_encode(ciphertext),
        }))?)
    }

    /// Open the note about this person. Anything else is no note.
    fn open(&self, user: &UserId, sealed: &Raw<Value>) -> Option<Note> {
        let sealed: SealedNote = sealed.deserialize_as_unchecked().ok()?;
        let nonce: [u8; 24] = base64_decode(&sealed.nonce).ok()?.try_into().ok()?;
        let ciphertext = base64_decode(&sealed.ciphertext).ok()?;
        let aad = self.event_type(user);
        let plaintext = self
            .cipher()
            .decrypt(&XNonce::from(nonce), Payload { msg: &ciphertext, aad: aad.as_bytes() })
            .ok()?;

        serde_json::from_slice(&plaintext).ok().filter(|note: &Note| note.user == user)
    }
}

/// What became of the word of another device on who somebody is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownAs {
    /// This device knows nobody by that address yet.
    NobodyYet,
    /// This device goes by it, and the server shows the same one.
    TheSame,
    /// This device goes by it from now on, and the server shows somebody else.
    SomebodyElseIsShown,
    /// What this device knows counts more, and stays.
    KnownBetterHere,
}

/// Whose notes have to be looked at. When the app starts that's everyone.
#[derive(Debug)]
pub(crate) struct NotesToLookAt {
    everyone: bool,
    /// The people whose keys came since then, with whether their note has to be
    /// looked at. Not all of them are in the store's list of tracked users.
    seen: BTreeMap<OwnedUserId, bool>,
}

impl Default for NotesToLookAt {
    fn default() -> Self {
        Self { everyone: true, seen: BTreeMap::new() }
    }
}

impl NotesToLookAt {
    /// Something came or changed about these people.
    pub(crate) fn add<'a>(&mut self, people: impl IntoIterator<Item = &'a UserId>) {
        self.seen.extend(people.into_iter().map(|user| (user.to_owned(), true)));
    }
}

impl OlmMachine {
    /// The people whose notes have to be looked at, each with the type of the
    /// event in the account's data. For each of them
    /// [`OlmMachine::exchange_checked_note`] has to be called.
    ///
    /// These are the people whose keys came or changed since the last call, or
    /// everyone after [`OlmMachine::look_at_checked_notes_again`].
    pub async fn checked_notes_to_look_at(&self) -> StoreResult<Vec<(OwnedUserId, String)>> {
        // Without the keys it has to be done later.
        let Some(keys) = self.note_keys().await else { return Ok(vec![]) };
        let store = self.store().crypto_store();
        let (everyone, mut people): (_, Vec<_>) = {
            let mut notes = store.checked_notes.lock().await;
            let everyone = std::mem::take(&mut notes.everyone);
            let seen = notes.seen.iter_mut();
            let people = seen.filter_map(|(user, look)| {
                (std::mem::take(look) || everyone).then(|| user.clone())
            });
            (everyone, people.collect())
        };
        if everyone {
            people.extend(store.load_tracked_users().await?.into_iter().map(|user| user.user_id));
            people.sort();
            people.dedup();
        }

        let mut result = Vec::new();
        for user in people {
            if let Some(UserIdentityData::Other(_)) = store.get_user_identity(&user).await? {
                let event_type = keys.event_type(&user);
                result.push((user, event_type));
            }
        }

        Ok(result)
    }

    /// A note came, or one couldn't be exchanged.
    pub async fn look_at_checked_notes_again(&self) {
        self.store().crypto_store().checked_notes.lock().await.everyone = true;
    }

    /// Take in what the note about this person says, if there is one. Returns
    /// what the note should say, if that's something else.
    pub async fn exchange_checked_note(
        &self,
        user: &UserId,
        sealed: Option<&Raw<Value>>,
    ) -> StoreResult<Option<Raw<Value>>> {
        let Some(keys) = self.note_keys().await else { return Ok(None) };
        let theirs = sealed.and_then(|sealed| {
            let note = keys.open(user, sealed);
            if note.is_none() {
                warn!(?user, "The note about someone can't be read");
            }
            note
        });

        // One that was removed can still write notes, and nothing in them says whose they are.
        // The others tell us what they know by themselves, see `know_as`.
        let is_any_out = !self.store().who_is_kept_out(self.user_id()).await?.is_empty();
        let store = self.store().crypto_store();
        let ours = {
            let _guard = store.identities_lock.lock().await;
            let Some(UserIdentityData::Other(identity)) = store.get_user_identity(user).await?
            else {
                return Ok(None);
            };

            if let Some(note) = &theirs
                && !is_any_out
                && identity.take_in(note)
            {
                info!(?user, "Another device knew more about an identity");
                let own = store.get_user_identity(self.user_id()).await?;
                if own
                    .as_ref()
                    .and_then(|own| own.own())
                    .is_some_and(|own| own.is_verified() && own.is_identity_signed(&identity))
                {
                    identity.mark_as_previously_verified();
                }
                let changed = vec![identity.clone().into()];
                store
                    .save_changes(Changes {
                        identities: IdentityChanges { changed, ..Default::default() },
                        ..Default::default()
                    })
                    .await?;
            }
            identity.hybrid()
        };
        if ours.fingerprint().is_none() && theirs.is_some() {
            // Another device has seen a certificate that the server didn't show us yet.
            let cache = self.store().cache().await?;
            let key_query_manager = &self.inner.identity_manager.key_query_manager;
            key_query_manager.synced(&cache).await?.mark_user_as_changed(user).await?;
        }
        let ours = ours.note(user);

        let mut sent = self.inner.sent_notes.lock().await;
        if let Some(theirs) = &theirs
            && sent.get(user).is_some_and(|note| note.says_the_same(theirs))
        {
            // The server has shown us the one that we sent. What comes from now on is newer.
            sent.remove(user);
        }
        // It doesn't matter who wrote it when, as long as it says the same.
        let is_news = |ours: &Note| match &theirs {
            Some(theirs) if is_any_out => HybridIdentity::is_news_for(ours, theirs),
            Some(theirs) => !theirs.says_the_same(ours),
            None => true,
        };
        let Some(ours) = ours.filter(is_news) else { return Ok(None) };
        // The server may not show it to us at once.
        if sent.get(user).is_some_and(|note| note.says_the_same(&ours)) {
            return Ok(None);
        }
        let content = keys.seal(&ours)?;
        sent.insert(user.to_owned(), ours);

        Ok(Some(content))
    }

    /// Another device of this user knows this person by that fingerprint, as
    /// [`UserIdentity::fingerprint`] and [`UserIdentity::known_since`] say it.
    /// What the user decided counts more than what a device just saw first. Of
    /// two decisions the later one counts, and of two first looks the earlier
    /// one. If somebody else is shown here than the one who counts, they count
    /// as changed from now on. `checked` says that the user compared them there,
    /// and `earlier` is what [`UserIdentity::earlier`] says there. `who` is the ID
    /// of that device, and `through` what [`UserIdentity::heard_from`] says there.
    /// We heard it first at the time `at`, in milliseconds since 1970 by the
    /// server's clock.
    ///
    /// [`UserIdentity::fingerprint`]: crate::UserIdentity::fingerprint
    /// [`UserIdentity::known_since`]: crate::UserIdentity::known_since
    /// [`UserIdentity::earlier`]: crate::UserIdentity::earlier
    #[allow(clippy::too_many_arguments)]
    pub async fn know_as(
        &self,
        user: &UserId,
        fingerprint: &str,
        by_user: bool,
        since: u64,
        checked: bool,
        earlier: &[String],
        who: &str,
        through: &[(String, u64)],
        at: u64,
    ) -> StoreResult<KnownAs> {
        let read = |one: &str| Fingerprint::try_from(base64_decode(one).ok()?).ok();
        let Some(fingerprint) = read(fingerprint) else {
            return Ok(KnownAs::NobodyYet);
        };
        let time = |at: u64| MilliSecondsSinceUnixEpoch(at.try_into().unwrap_or(UInt::MAX));
        let since = time(since);
        let store = self.store().crypto_store();
        let _guard = store.identities_lock.lock().await;
        let Some(UserIdentityData::Other(identity)) = store.get_user_identity(user).await? else {
            return Ok(KnownAs::NobodyYet);
        };
        let was_changed = identity.has_pin_violation();
        let is_news = identity.told(Told {
            fingerprint,
            by_user,
            since,
            checked,
            earlier: earlier.iter().filter_map(|one| read(one)).collect(),
            who: who.to_owned(),
            through: through.iter().map(|(who, at)| (who.clone(), time(*at))).collect(),
            at: time(at),
        });
        let answer = if identity.known_as() != Some(fingerprint) {
            match identity.known_as() {
                Some(_) => KnownAs::KnownBetterHere,
                None => KnownAs::NobodyYet,
            }
        } else if identity.has_pin_violation() && !was_changed {
            KnownAs::SomebodyElseIsShown
        } else {
            KnownAs::TheSame
        };
        if !is_news {
            return Ok(answer);
        }
        let changed = vec![identity.into()];
        store
            .save_changes(Changes {
                identities: IdentityChanges { changed, ..Default::default() },
                ..Default::default()
            })
            .await?;
        Ok(answer)
    }

    /// A device of this user was removed at this time, by the clock of this one.
    /// What the notes have said since then doesn't count. Returns whose
    /// identity we know otherwise now.
    pub async fn doubt_notes(
        &self,
        since: MilliSecondsSinceUnixEpoch,
    ) -> StoreResult<Vec<OwnedUserId>> {
        self.know_otherwise(|identity| identity.doubt_notes(since)).await
    }

    /// These devices of this user were removed, each at its time by the server's
    /// clock. What they have said since then about who somebody is doesn't
    /// count, see [`Self::know_as`]. Returns the same as [`Self::doubt_notes`].
    pub async fn doubt_told(
        &self,
        out: &BTreeMap<String, MilliSecondsSinceUnixEpoch>,
    ) -> StoreResult<Vec<OwnedUserId>> {
        self.know_otherwise(|identity| identity.doubt_told(out)).await
    }

    async fn know_otherwise(
        &self,
        change: impl Fn(&OtherUserIdentityData) -> bool,
    ) -> StoreResult<Vec<OwnedUserId>> {
        let store = self.store().crypto_store();
        let mut people: BTreeSet<_> =
            store.checked_notes.lock().await.seen.keys().cloned().collect();
        people.extend(store.load_tracked_users().await?.into_iter().map(|user| user.user_id));

        let _guard = store.identities_lock.lock().await;
        let mut changed = Vec::new();
        let mut who = Vec::new();
        for user in people {
            if let Some(UserIdentityData::Other(identity)) = store.get_user_identity(&user).await?
                && change(&identity)
            {
                changed.push(identity.into());
                who.push(user);
            }
        }
        if !changed.is_empty() {
            let identities = IdentityChanges { changed, ..Default::default() };
            store.save_changes(Changes { identities, ..Default::default() }).await?;
        }

        Ok(who)
    }

    /// The note about this person couldn't be sent.
    pub async fn checked_note_was_not_sent(&self, user: &UserId) {
        self.inner.sent_notes.lock().await.remove(user);
        self.look_at_checked_notes_again().await;
    }

    async fn note_keys(&self) -> Option<NoteKeys> {
        let private_identity = self.store().private_identity().lock().await.clone();
        let user_signing_key = private_identity.user_signing_key.lock().await;
        let seed = Zeroizing::new(user_signing_key.as_ref()?.export_seed());

        NoteKeys::new(&seed)
    }
}
