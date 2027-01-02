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

//! Who is at the other end of an Olm session.
//!
//! In Olm the first message proves its sender with X25519 alone. So a device
//! with a certificate also signs the session with its ML-DSA key. The signature
//! travels inside the encrypted messages, until the other side says that it has
//! seen it:
//!
//! ```text
//! "io.github.orion2809.session_signature": ML-DSA-65 over "session" and
//!     user ID, device ID, Ed25519 and Curve25519 key of the signer,
//!     the same four of the other side, session ID
//! "io.github.orion2809.session_proven": true
//! ```
//!
//! If we opened the session, the one-time key proves the other side already: it
//! has an ML-DSA signature, and only its owner can answer.
//!
//! Sessions are kept by the Curve25519 key of the other side. Two devices can
//! show the same one, and whoever breaks X25519 can use it too. So a session
//! also says which device it was that proved itself, and it counts for no
//! other.

use ruma::{
    MilliSecondsSinceUnixEpoch,
    OwnedDeviceId, OwnedUserId,
    events::AnyToDeviceEvent,
    serde::{JsonObject, Raw},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vodozemac::{
    Ed25519PublicKey, LabelledMessage, MlDsa65PublicKey, MlDsa65SecretKey, MlDsa65Signature,
};

use super::{ONLY_FOR_READING, Session};
use crate::{DeviceData, SignatureError, types::DeviceKeys};

const SIGNATURE: &str = "io.github.orion2809.session_signature";
const PROVEN: &str = "io.github.orion2809.session_proven";
/// What fills up the message.
pub(super) const PAD: &str = "io.github.orion2809.pad";

/// What proves that a session is with the device that it seems to be with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SessionProof {
    /// Only X25519, and the device didn't sign its sessions yet when we saw this
    /// one. That's also what all sessions from before the update have.
    #[default]
    Classical,
    /// Only X25519, although the device signs its sessions.
    Missing,
    /// The device's ML-DSA key.
    MlDsa,
}

/// The device that a session is with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OtherSide {
    user: OwnedUserId,
    device: OwnedDeviceId,
    key: Ed25519PublicKey,
}

impl OtherSide {
    fn of(device: &DeviceData) -> Option<Self> {
        Some(Self {
            user: device.user_id().to_owned(),
            device: device.device_id().to_owned(),
            key: device.ed25519_key()?,
        })
    }

    fn is(&self, device: &DeviceData) -> bool {
        self.user == device.user_id()
            && self.device == device.device_id()
            && Some(self.key) == device.ed25519_key()
    }
}

/// How far the two sides of a session have proved to each other who they are.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionTrust {
    proof: SessionProof,
    /// Whom the proof is about. Sessions that were stored without it take the
    /// first device that they are used with.
    #[serde(default)]
    with: Option<OtherSide>,
    /// The other side said that it knows it's us.
    other_is_sure: bool,
    /// When the last message came over the session, in milliseconds since 1970. It
    /// stands here because all copies of a session share this.
    #[serde(default)]
    opened: u64,
    /// Nothing is sent over it any more.
    #[serde(default)]
    only_for_reading: bool,
}

/// The two fields of a message that are about its session.
#[derive(Default, Deserialize)]
struct Fields {
    #[serde(default, rename = "io.github.orion2809.session_signature")]
    signature: Option<Value>,
    #[serde(default, rename = "io.github.orion2809.session_proven")]
    proven: Option<Value>,
}

impl SessionTrust {
    pub(super) fn new(proof: SessionProof) -> Self {
        Self { proof, with: None, other_is_sure: false, opened: 0, only_for_reading: false }
    }
}

/// The message without what is about its session, for the app.
pub(super) fn without_fields(message: Raw<AnyToDeviceEvent>) -> Raw<AnyToDeviceEvent> {
    let Ok(mut fields) = message.deserialize_as_unchecked::<JsonObject>() else { return message };
    fields.remove(SIGNATURE);
    fields.remove(PROVEN);
    fields.remove(PAD);

    Raw::new(&fields).map(Raw::cast_unchecked).unwrap_or(message)
}

impl Session {
    /// When the other side wrote over it the last time, as far as it came here.
    pub(crate) fn last_opened(&self) -> u64 {
        self.trust.read().opened
    }

    /// A copy of it that is saved later doesn't change that.
    pub(crate) fn use_only_for_reading(&mut self) {
        self.creation_time = ONLY_FOR_READING;
        self.trust.write().only_for_reading = true;
    }

    /// Also those of which an app from before noted only the time.
    pub(crate) fn is_only_for_reading(&self) -> bool {
        self.creation_time == ONLY_FOR_READING || self.trust.read().only_for_reading
    }

    pub(super) fn was_opened_now(&self) {
        self.trust.write().opened = MilliSecondsSinceUnixEpoch::now().get().into();
    }

    /// What proves that the session is with the right device.
    #[cfg(test)]
    pub(crate) fn proof(&self) -> SessionProof {
        self.trust.read().proof
    }

    /// Did anybody prove more than X25519 can?
    pub(crate) fn is_proven(&self) -> bool {
        self.trust.read().proof != SessionProof::Missing
    }

    /// Is the session with this device, as far as we know? It isn't if it was
    /// with another one before that shows the same Curve25519 key.
    pub(crate) fn may_be_with(&self, device: &DeviceData) -> bool {
        self.trust.read().with.as_ref().is_none_or(|with| with.is(device))
    }

    /// What proves that the session is with this device.
    pub(crate) fn proof_for(&self, device: &DeviceData) -> SessionProof {
        if self.may_be_with(device) { self.trust.read().proof } else { SessionProof::Missing }
    }

    /// Remember what proves that the session is with this device. What we
    /// learned about another one before isn't lost for it.
    pub(crate) fn set_proof(&self, proof: SessionProof, device: &DeviceData) {
        if self.may_be_with(device) {
            let mut trust = self.trust.write();
            trust.proof = proof;
            trust.with = OtherSide::of(device);
        }
    }

    /// From now on the other side has to sign the session. Returns `false` if it
    /// had to before.
    pub(crate) fn close_if_classical(&self) -> bool {
        let mut trust = self.trust.write();
        let was_classical = trust.proof == SessionProof::Classical;
        if was_classical {
            trust.proof = SessionProof::Missing;
        }
        was_classical
    }

    /// Put our signature into a message, unless the other side has seen it.
    pub(super) fn sign(
        &self,
        message: &mut Value,
        recipient: &DeviceData,
        key: Option<&MlDsa65SecretKey>,
    ) -> Result<(), SignatureError> {
        if self.proof_for(recipient) == SessionProof::MlDsa {
            message[PROVEN] = true.into();
        }
        let other_is_sure = self.trust.read().other_is_sure;
        if let Some(key) = key.filter(|_| !other_is_sure) {
            let statement = self.statement(&self.our_device_keys, recipient.as_device_keys())?;
            message[SIGNATURE] = key.sign(&statement)?.to_base64().into();
        }

        Ok(())
    }

    /// Look at what a message of the other side says about the session. Returns
    /// `false` if it holds a signature that isn't right, or if the session is
    /// with another device.
    ///
    /// The `device` is the one that the session seems to be with, and `key` its
    /// ML-DSA key.
    pub(super) fn check_signature(
        &self,
        message: &str,
        device: &DeviceData,
        key: &MlDsa65PublicKey,
    ) -> bool {
        let fields: Fields = serde_json::from_str(message).unwrap_or_default();
        if !self.may_be_with(device) {
            return false;
        }
        let Some(signature) = fields.signature else { return true };

        let is_right = || {
            let statement = self.statement(device.as_device_keys(), &self.our_device_keys)?;
            let signature = MlDsa65Signature::from_base64(signature.as_str().unwrap_or_default())?;
            key.verify(&statement, &signature)?;
            Ok::<_, SignatureError>(())
        };
        if is_right().is_err() {
            return false;
        }

        self.set_proof(SessionProof::MlDsa, device);
        true
    }

    /// The other side knows who we are, so our signature can stay out from now
    /// on.
    pub(super) fn note_if_other_is_sure(&self, message: &str) {
        let fields: Fields = serde_json::from_str(message).unwrap_or_default();

        if fields.proven == Some(Value::Bool(true)) {
            self.trust.write().other_is_sure = true;
        }
    }

    fn statement(
        &self,
        signer: &DeviceKeys,
        other: &DeviceKeys,
    ) -> Result<LabelledMessage, SignatureError> {
        let mut fields = Vec::new();
        for device in [signer, other] {
            let ed25519 = device.ed25519_key().ok_or(SignatureError::MissingSigningKey)?;
            let curve25519 = device.curve25519_key().ok_or(SignatureError::MissingSigningKey)?;
            fields.extend([
                device.user_id.as_bytes().to_vec(),
                device.device_id.as_bytes().to_vec(),
                ed25519.as_bytes().to_vec(),
                curve25519.as_bytes().to_vec(),
            ]);
        }
        fields.push(self.session_id().as_bytes().to_vec());
        let fields: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();

        Ok(LabelledMessage::new("session", &fields))
    }
}
