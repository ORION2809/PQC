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

use ruma::{
    events::AnyToDeviceEvent,
    serde::{JsonObject, Raw},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vodozemac::{LabelledMessage, MlDsa65PublicKey, MlDsa65SecretKey, MlDsa65Signature};

use super::Session;
use crate::{DeviceData, SignatureError, types::DeviceKeys};

const SIGNATURE: &str = "io.github.orion2809.session_signature";
const PROVEN: &str = "io.github.orion2809.session_proven";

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

/// How far the two sides of a session have proved to each other who they are.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct SessionTrust {
    proof: SessionProof,
    /// The other side said that it knows it's us.
    other_is_sure: bool,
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
        Self { proof, other_is_sure: false }
    }
}

/// The message without what is about its session, for the app.
pub(super) fn without_fields(message: Raw<AnyToDeviceEvent>) -> Raw<AnyToDeviceEvent> {
    let Ok(mut fields) = message.deserialize_as_unchecked::<JsonObject>() else { return message };
    fields.remove(SIGNATURE);
    fields.remove(PROVEN);

    Raw::new(&fields).map(Raw::cast_unchecked).unwrap_or(message)
}

impl Session {
    /// What proves that the session is with the right device.
    pub(crate) fn proof(&self) -> SessionProof {
        self.trust.read().proof
    }

    pub(crate) fn set_proof(&self, proof: SessionProof) {
        self.trust.write().proof = proof;
    }

    /// Put our signature into a message, unless the other side has seen it.
    pub(super) fn sign(
        &self,
        message: &mut Value,
        recipient: &DeviceData,
        key: Option<&MlDsa65SecretKey>,
    ) -> Result<(), SignatureError> {
        let trust = *self.trust.read();

        if trust.proof == SessionProof::MlDsa {
            message[PROVEN] = true.into();
        }
        if let Some(key) = key.filter(|_| !trust.other_is_sure) {
            let statement = self.statement(&self.our_device_keys, recipient.as_device_keys())?;
            message[SIGNATURE] = key.sign(&statement)?.to_base64().into();
        }

        Ok(())
    }

    /// Look at what a message of the other side says about the session. Returns
    /// `false` if it holds a signature that isn't right.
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

        self.set_proof(SessionProof::MlDsa);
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
