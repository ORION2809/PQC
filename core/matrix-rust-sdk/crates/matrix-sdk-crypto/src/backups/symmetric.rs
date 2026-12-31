//! An encrypted room key backup that has nothing for a quantum computer to
//! break.
//!
//! The backup in the Matrix specification wraps every room key to a Curve25519
//! public key, so a server that keeps the backup today can open it once
//! Curve25519 falls. It also lets anyone who knows the public key, the server
//! included, add room keys of their own.
//!
//! This backup uses one random 32-byte key and XChaCha20-Poly1305 only:
//!
//! - The server can't read a room key, now or later.
//! - The server can't forge one either, so a restored room key keeps what the
//!   device knew about its sender, instead of coming back as "unknown sender".
//! - Room and session are part of what is authenticated, so entries can't be
//!   swapped between sessions.
//!
//! What the server can still do is lose or withhold entries, and see how many
//! there are.

use std::fmt;

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use rand::Rng;
use ruma::RoomId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use thiserror::Error;
use vodozemac::{base64_decode, base64_encode};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::olm::{InboundGroupSession, PickledInboundGroupSession};

/// The name of this backup algorithm on the server.
pub const ALGORITHM: &str = "io.github.orion2809.megolm_backup.v1.xchacha20-poly1305";

/// The name under which the backup key is kept in secret storage.
pub const SECRET_NAME: &str = "io.github.orion2809.megolm_backup.v1";

const PAD_TO: usize = 512;

/// Something went wrong while opening a backed up room key.
#[derive(Debug, Error)]
pub enum SymmetricBackupError {
    /// The text isn't a backup key.
    #[error("this isn't a valid backup key")]
    InvalidKey,
    /// The entry doesn't have the right form.
    #[error("the backed up room key doesn't have the right form")]
    Malformed,
    /// The entry was made with another key or for another session, or it was
    /// changed.
    #[error("the backed up room key can't be opened with this backup key")]
    Decryption,
    /// The entry opened, but doesn't hold the session it is filed under.
    #[error("the backed up room key belongs to another session")]
    WrongSession,
}

/// The secret key of a symmetric room key backup.
#[derive(Clone, Zeroize, ZeroizeOnDrop, PartialEq, Eq)]
pub struct SymmetricBackupKey([u8; 32]);

impl fmt::Debug for SymmetricBackupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SymmetricBackupKey").field(&"..").finish()
    }
}

#[derive(Serialize, Deserialize)]
struct SealedSession {
    nonce: String,
    ciphertext: String,
}

impl SymmetricBackupKey {
    /// Create a new random key.
    pub fn new() -> Self {
        Self(random_bytes())
    }

    /// Read a key from its base64 form.
    pub fn from_base64(key: &str) -> Result<Self, SymmetricBackupError> {
        let bytes = Zeroizing::new(
            base64_decode(key.trim()).map_err(|_| SymmetricBackupError::InvalidKey)?,
        );
        Ok(Self(bytes.as_slice().try_into().map_err(|_| SymmetricBackupError::InvalidKey)?))
    }

    /// Write the key as base64, to keep it in secret storage.
    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(base64_encode(self.0))
    }

    /// The public description of a backup made with this key.
    ///
    /// It holds a value derived from the key, which tells whether a key fits
    /// the backup and doesn't help to find the key.
    pub fn auth_data(&self) -> Value {
        json!({ "key_check": base64_encode(*self.derive::<32>(b"check")) })
    }

    /// Does this key fit the backup with the given description?
    pub fn matches(&self, auth_data: &Value) -> bool {
        use subtle::ConstantTimeEq;

        auth_data
            .get("key_check")
            .and_then(Value::as_str)
            .and_then(|check| base64_decode(check).ok())
            .is_some_and(|check| bool::from(check.as_slice().ct_eq(&*self.derive::<32>(b"check"))))
    }

    /// Encrypt a room key, in the form that the server's key backup API takes.
    pub async fn seal(&self, session: &InboundGroupSession) -> Value {
        let mut pickle = session.pickle().await;
        // Whether a session is backed up is only known to the device.
        pickle.backed_up = false;
        pickle.from_backup = None;

        let mut plaintext =
            Zeroizing::new(serde_json::to_vec(&pickle).expect("A room key is always valid JSON"));
        // JSON allows spaces at the end. They hide the exact length.
        let length = plaintext.len().next_multiple_of(PAD_TO);
        plaintext.resize(length, b' ');

        let nonce: [u8; 24] = random_bytes();
        let ciphertext = self
            .cipher()
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &plaintext,
                    aad: &associated_data(session.room_id(), session.session_id()),
                },
            )
            .expect("A room key is never too long to encrypt");

        json!({
            "first_message_index": session.first_known_index(),
            "forwarded_count": 0,
            // A server keeps the first copy of a key, unless a later one says this.
            "is_verified": !session.sender_data.should_recalculate(),
            "session_data": SealedSession {
                nonce: base64_encode(nonce),
                ciphertext: base64_encode(ciphertext),
            },
        })
    }

    /// Decrypt a room key that [`SymmetricBackupKey::seal`] encrypted.
    pub fn open(
        &self,
        room_id: &RoomId,
        session_id: &str,
        backed_up: &Value,
    ) -> Result<InboundGroupSession, SymmetricBackupError> {
        let sealed = backed_up
            .get("session_data")
            .and_then(|data| SealedSession::deserialize(data).ok())
            .ok_or(SymmetricBackupError::Malformed)?;
        let nonce: [u8; 24] = base64_decode(&sealed.nonce)
            .ok()
            .and_then(|nonce| nonce.try_into().ok())
            .ok_or(SymmetricBackupError::Malformed)?;
        let ciphertext =
            base64_decode(&sealed.ciphertext).map_err(|_| SymmetricBackupError::Malformed)?;

        let plaintext = Zeroizing::new(
            self.cipher()
                .decrypt(
                    &XNonce::from(nonce),
                    Payload { msg: &ciphertext, aad: &associated_data(room_id, session_id) },
                )
                .map_err(|_| SymmetricBackupError::Decryption)?,
        );

        let pickle: PickledInboundGroupSession =
            serde_json::from_slice(&plaintext).map_err(|_| SymmetricBackupError::Malformed)?;
        let session =
            InboundGroupSession::from_pickle(pickle).map_err(|_| SymmetricBackupError::Malformed)?;

        if session.room_id() != room_id || session.session_id() != session_id {
            return Err(SymmetricBackupError::WrongSession);
        }

        Ok(session)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.derive::<32>(b"encrypt")).into())
    }

    fn derive<const N: usize>(&self, purpose: &[u8]) -> Zeroizing<[u8; N]> {
        let mut output = Zeroizing::new([0; N]);
        Hkdf::<Sha256>::new(None, &self.0)
            .expand_multi_info(&[ALGORITHM.as_bytes(), b"|", purpose], &mut *output)
            .expect("The output is short enough for HKDF");
        output
    }
}

impl Default for SymmetricBackupKey {
    fn default() -> Self {
        Self::new()
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

fn associated_data(room_id: &RoomId, session_id: &str) -> Vec<u8> {
    // Neither ID can hold a zero byte, so this can be read in one way only.
    [ALGORITHM.as_bytes(), room_id.as_bytes(), session_id.as_bytes()].join(&0)
}

#[cfg(test)]
mod tests {
    use matrix_sdk_test::async_test;
    use ruma::{device_id, room_id, user_id};
    use serde_json::json;

    use vodozemac::Ed25519SecretKey;

    use super::{SymmetricBackupError, SymmetricBackupKey};
    use crate::{
        Account,
        olm::{InboundGroupSession, SenderData},
    };

    async fn session() -> InboundGroupSession {
        let account = Account::with_device_id(user_id!("@alice:localhost"), device_id!("ALICE"));
        account.create_group_session_pair_with_defaults(room_id!("!a:localhost")).await.1
    }

    #[async_test]
    async fn test_round_trip() {
        let key = SymmetricBackupKey::new();
        let session = session().await;
        let sealed = key.seal(&session).await;

        let text = sealed.to_string();
        assert!(!text.contains(&session.sender_key().to_base64()));
        assert!(!text.contains("curve25519"));

        let key = SymmetricBackupKey::from_base64(&key.to_base64()).unwrap();
        let opened = key.open(session.room_id(), session.session_id(), &sealed).unwrap();

        assert_eq!(opened.session_id(), session.session_id());
        assert_eq!(opened.first_known_index(), session.first_known_index());
        assert_eq!(opened.sender_data, session.sender_data);
        assert_eq!(opened.has_been_imported(), session.has_been_imported());
    }

    #[async_test]
    async fn test_a_copy_that_knows_the_sender_replaces_one_that_does_not() {
        let key = SymmetricBackupKey::new();
        let mut session = session().await;
        session.sender_data = SenderData::unknown();
        assert_eq!(key.seal(&session).await["is_verified"], false);

        // Of two copies the server keeps the one that says so.
        session.sender_data = SenderData::sender_verified(
            user_id!("@alice:localhost"),
            device_id!("ALICE"),
            Ed25519SecretKey::new().public_key(),
        );
        assert_eq!(key.seal(&session).await["is_verified"], true);
    }

    #[async_test]
    async fn test_changed_or_moved_entries_are_refused() {
        let key = SymmetricBackupKey::new();
        let session = session().await;
        let sealed = key.seal(&session).await;
        let open = |key: &SymmetricBackupKey, room, id: &str, value: &serde_json::Value| {
            key.open(room, id, value).map(|_| ())
        };

        assert!(matches!(
            open(&SymmetricBackupKey::new(), session.room_id(), session.session_id(), &sealed),
            Err(SymmetricBackupError::Decryption)
        ));
        assert!(matches!(
            open(&key, room_id!("!b:localhost"), session.session_id(), &sealed),
            Err(SymmetricBackupError::Decryption)
        ));
        assert!(matches!(
            open(&key, session.room_id(), "other", &sealed),
            Err(SymmetricBackupError::Decryption)
        ));

        let mut changed = sealed.clone();
        let ciphertext = changed["session_data"]["ciphertext"].as_str().unwrap();
        let first = if ciphertext.starts_with('A') { "B" } else { "A" };
        changed["session_data"]["ciphertext"] = json!(format!("{first}{}", &ciphertext[1..]));
        assert!(matches!(
            open(&key, session.room_id(), session.session_id(), &changed),
            Err(SymmetricBackupError::Decryption)
        ));
        assert!(matches!(
            open(&key, session.room_id(), session.session_id(), &json!({})),
            Err(SymmetricBackupError::Malformed)
        ));
    }

    #[test]
    fn test_key_check() {
        let key = SymmetricBackupKey::new();
        assert!(key.matches(&key.auth_data()));
        assert!(!SymmetricBackupKey::new().matches(&key.auth_data()));
        assert!(!key.matches(&json!({})));
        assert!(SymmetricBackupKey::from_base64("AAAA").is_err());
    }
}
