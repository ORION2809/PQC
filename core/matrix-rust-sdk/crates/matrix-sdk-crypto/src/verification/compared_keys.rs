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

//! What two people compare when they compare pictures.
//!
//! In Matrix the pictures depend on an X25519 exchange, and the keys that get
//! marked as checked aren't part of it. Here the pictures depend on those keys
//! as well: both sides put in a hash of all keys of each device and of its
//! owner's identity, as they hold them when the comparison starts. If the
//! pictures are the same, so are the keys.
//!
//! A new device of our own has no certificate yet, so nobody knows its ML-DSA
//! key. It shows the key in its request for a comparison, or in its answer to
//! one, as `io.github.orion2809.ml_dsa_65`. That needs no signature, since the
//! pictures cover it.

use ruma::{DeviceId, OwnedDeviceId, OwnedUserId, events::AnyToDeviceEventContent, serde::Raw};
use serde::Deserialize;
use serde_json::Value;
use vodozemac::{LabelledMessage, MlDsa65PublicKey};

use crate::{
    DeviceData, OwnUserIdentityData, UserIdentityData,
    identities::certificate::{Fingerprint, HybridDevice},
    olm::StaticAccountData,
    types::requests::ToDeviceRequest,
};

/// The way of agreeing on pictures that depend on all the keys. It's the only
/// one that we offer and take.
pub(super) const PROTOCOL: &str = "io.github.orion2809.curve25519-hkdf-sha256.hybrid.1";

const ML_DSA_KEY: &str = "io.github.orion2809.ml_dsa_65";

/// All that a comparison is about.
#[derive(Clone, Debug)]
pub(crate) struct ComparedKeys {
    /// A hash of our keys, and one of the other side's.
    ours: [u8; 32],
    theirs: [u8; 32],
    their_fingerprint: Fingerprint,
    their_device: HybridDevice,
    /// What the device had when this began: a certificate for the identity that
    /// they had before this one. It's no reason to refuse the new one.
    outdated: Option<Fingerprint>,
}

impl ComparedKeys {
    /// Collect the keys, or `None` if one is missing.
    pub(super) fn new(
        account: &StaticAccountData,
        our_ml_dsa_key: Option<&MlDsa65PublicKey>,
        our_fingerprint: Option<Fingerprint>,
        their_device: &DeviceData,
        their_identity: Option<&UserIdentityData>,
        outdated: Option<Fingerprint>,
    ) -> Option<Self> {
        let their_fingerprint = their_identity?.fingerprint()?;
        let hybrid = their_device.hybrid()?.clone();
        // A certificate for another identity is none for the one that gets marked as checked.
        if hybrid.fingerprint != their_fingerprint {
            return None;
        }

        let ours = LabelledMessage::new(
            PURPOSE,
            &[
                &our_fingerprint?,
                account.user_id.as_bytes(),
                account.device_id.as_bytes(),
                account.identity_keys.ed25519.as_bytes(),
                account.identity_keys.curve25519.as_bytes(),
                our_ml_dsa_key?.as_bytes(),
            ],
        );
        let theirs = LabelledMessage::new(
            PURPOSE,
            &[
                &their_fingerprint,
                their_device.user_id().as_bytes(),
                their_device.device_id().as_bytes(),
                their_device.ed25519_key()?.as_bytes(),
                their_device.curve25519_key()?.as_bytes(),
                hybrid.ml_dsa_key.as_bytes(),
            ],
        );

        Some(Self {
            ours: ours.digest(),
            theirs: theirs.digest(),
            their_fingerprint,
            their_device: hybrid,
            outdated,
        })
    }

    /// What goes into the text that the pictures are made from.
    pub(super) fn text(&self, we_started: bool) -> String {
        let (first, second) =
            if we_started { (self.ours, self.theirs) } else { (self.theirs, self.ours) };

        format!("|{}|{}", vodozemac::base64_encode(first), vodozemac::base64_encode(second))
    }

    /// Is this the identity that was compared?
    pub(super) fn is_about_identity(&self, identity: &UserIdentityData) -> bool {
        identity.fingerprint() == Some(self.their_fingerprint)
    }

    /// Give the device, as it's stored now, the ML-DSA key that was compared.
    /// Returns `false` if it has another one by now.
    pub(super) fn add_to(&self, device: &mut DeviceData) -> bool {
        let is_other = |hybrid: &HybridDevice| {
            hybrid.ml_dsa_key != self.their_device.ml_dsa_key
                || (hybrid.fingerprint != self.their_device.fingerprint
                    && Some(hybrid.fingerprint) != self.outdated)
        };
        if device.hybrid().is_some_and(is_other) {
            return false;
        }

        device.set_hybrid(Some(self.their_device.clone()));
        true
    }
}

const PURPOSE: &str = "compared device";

/// A key that a new device of ours has just shown.
#[derive(Clone, Debug)]
pub(crate) struct ShownKey {
    pub(super) sender: OwnedUserId,
    pub(super) device: OwnedDeviceId,
    pub(super) flow_id: String,
    pub(super) key: MlDsa65PublicKey,
}

impl ShownKey {
    /// Look for a key in a request for a comparison, or in an answer to one.
    pub(super) fn in_event<T>(event: &Raw<T>) -> Option<Self> {
        #[derive(Deserialize)]
        struct Event {
            sender: OwnedUserId,
            content: Content,
        }

        #[derive(Deserialize)]
        struct Content {
            from_device: OwnedDeviceId,
            transaction_id: String,
            #[serde(rename = "io.github.orion2809.ml_dsa_65")]
            key: String,
        }

        let Event { sender, content } = event.deserialize_as_unchecked().ok()?;

        Some(Self {
            sender,
            device: content.from_device,
            flow_id: content.transaction_id,
            key: MlDsa65PublicKey::from_base64(&content.key).ok()?,
        })
    }

    pub(super) fn key(&self) -> &MlDsa65PublicKey {
        &self.key
    }

    pub(super) fn is_from(&self, device: &DeviceData, flow_id: &str) -> bool {
        let id: &DeviceId = &self.device;
        self.sender == device.user_id() && id == device.device_id() && self.flow_id == flow_id
    }

    /// The device with this key, as if it had a certificate for our identity.
    /// It must not be stored before the pictures were compared.
    pub(super) fn of_device(
        self,
        mut device: DeviceData,
        ours: &OwnUserIdentityData,
    ) -> DeviceData {
        if let Some(fingerprint) = ours.hybrid().fingerprint().copied() {
            // Whoever shows its key signs with it, too.
            let hybrid = HybridDevice { fingerprint, ml_dsa_key: self.key, signs_keys: true };
            device.set_hybrid(Some(hybrid));
        }

        device
    }
}

/// Put our ML-DSA key into a request for a comparison, or into our answer.
pub(super) fn show_our_key(request: &mut ToDeviceRequest, key: &MlDsa65PublicKey) {
    for content in request.messages.values_mut().flat_map(|devices| devices.values_mut()) {
        let Ok(mut fields) = content.deserialize_as_unchecked::<Value>() else { continue };
        fields[ML_DSA_KEY] = key.to_base64().into();
        if let Ok(with_key) = Raw::<AnyToDeviceEventContent>::from_json_string(fields.to_string()) {
            *content = with_key;
        }
    }
}
