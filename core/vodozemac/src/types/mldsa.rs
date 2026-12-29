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

//! ML-DSA-65 (FIPS 204) keys that stand next to an Ed25519 key.
//!
//! The arithmetic comes from `libcrux-ml-dsa`, always in its portable code,
//! for the reasons given in the `mlkem` module.
//!
//! An ML-DSA key is never made or stored by itself. It's derived from the seed
//! of the Ed25519 key it belongs to, so whoever has that seed has both, and
//! whoever only knows the Ed25519 key's scalar has just the one.
//!
//! These keys sign nothing but a [`LabelledMessage`].

use std::fmt::{Debug, Formatter};

use hkdf::Hkdf;
use libcrux_ml_dsa::{
    MLDSASignature, MLDSAVerificationKey,
    ml_dsa_65::{MLDSA65Signature, MLDSA65SigningKey, MLDSA65VerificationKey, portable},
};
use rand::{Rng, rng};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{Ed25519Keypair, Ed25519SecretKey, KeyError, SignatureError};
use crate::utilities::{base64_decode, base64_encode};

const SEED_LENGTH: usize = 32;
const EXPANDED_LENGTH: usize = 4032;

const SEED_INFO: &str = "io.github.orion2809.nacre/ml-dsa-65/seed/1/";

/// Which Ed25519 key an ML-DSA key belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MlDsaRole {
    /// The master key of an identity.
    Master,
    /// The key an identity signs its devices with.
    SelfSigning,
    /// The key of a single device.
    Device,
}

impl MlDsaRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::SelfSigning => "self-signing",
            Self::Device => "device",
        }
    }
}

/// The bytes that get signed: a label, what the signature is for, and the
/// facts it vouches for.
///
/// Each part comes with its length, so two different lists of parts never give
/// the same bytes. The label comes first, so these bytes are never a JSON
/// object either, which is what all other signatures in Matrix are made over.
#[derive(Clone, PartialEq, Eq)]
pub struct LabelledMessage(Vec<u8>);

impl LabelledMessage {
    /// What every message starts with. It's also the context of the ML-DSA
    /// signature.
    pub const LABEL: &str = "io.github.orion2809.nacre/signature/1";

    /// Put a message together.
    pub fn new(purpose: &str, fields: &[&[u8]]) -> Self {
        let mut message = [Self::LABEL.as_bytes(), &[0]].concat();

        for part in [purpose.as_bytes()].iter().chain(fields) {
            // Nothing that gets signed comes near 4 GiB.
            let length = u32::try_from(part.len()).unwrap_or(u32::MAX);
            message.extend_from_slice(&length.to_be_bytes());
            message.extend_from_slice(part);
        }

        Self(message)
    }

    /// The bytes to sign.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The SHA-256 hash of the bytes.
    pub fn digest(&self) -> [u8; 32] {
        Sha256::digest(&self.0).into()
    }
}

impl Debug for LabelledMessage {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "LabelledMessage(sha256:{})", base64_encode(self.digest()))
    }
}

/// An ML-DSA-65 public key.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct MlDsa65PublicKey(Box<[u8; Self::LENGTH]>);

impl MlDsa65PublicKey {
    /// The number of bytes an ML-DSA-65 public key has.
    pub const LENGTH: usize = 1952;

    /// Create the key from bytes. All that can be wrong with them is their
    /// number.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, KeyError> {
        exact("ML-DSA-65", bytes).map(Self)
    }

    /// View this key as a byte array.
    pub fn as_bytes(&self) -> &[u8; Self::LENGTH] {
        &self.0
    }

    /// Create the key from its base64 encoding.
    pub fn from_base64(input: &str) -> Result<Self, KeyError> {
        Self::from_slice(&base64_decode(input)?)
    }

    /// Encode the key as unpadded base64.
    pub fn to_base64(&self) -> String {
        base64_encode(self.as_bytes())
    }

    /// Check that the owner of this key signed the message.
    #[cfg(not(fuzzing))]
    pub fn verify(
        &self,
        message: &LabelledMessage,
        signature: &MlDsa65Signature,
    ) -> Result<(), SignatureError> {
        self.verify_bytes(message.as_bytes(), LabelledMessage::LABEL.as_bytes(), signature)
    }

    /// Fuzzing-only stub of verify().
    #[cfg(fuzzing)]
    pub fn verify(
        &self,
        _message: &LabelledMessage,
        _signature: &MlDsa65Signature,
    ) -> Result<(), SignatureError> {
        Ok(())
    }

    #[cfg_attr(fuzzing, expect(dead_code, reason = "The fuzzers take every signature as right"))]
    fn verify_bytes(
        &self,
        message: &[u8],
        context: &[u8],
        signature: &MlDsa65Signature,
    ) -> Result<(), SignatureError> {
        let key: MLDSA65VerificationKey = MLDSAVerificationKey::new(*self.0);
        let signature: MLDSA65Signature = MLDSASignature::new(*signature.0);

        portable::verify(&key, message, context, &signature).map_err(|_| SignatureError::MlDsa)
    }
}

impl Debug for MlDsa65PublicKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        // The full key is two kilobytes, a digest identifies it.
        write!(f, "MlDsa65PublicKey(sha256:{})", base64_encode(Sha256::digest(self.as_bytes())))
    }
}

impl Serialize for MlDsa65PublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for MlDsa65PublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_base64(&key).map_err(serde::de::Error::custom)
    }
}

/// An ML-DSA-65 signature.
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa65Signature(Box<[u8; Self::LENGTH]>);

impl MlDsa65Signature {
    /// The number of bytes an ML-DSA-65 signature has.
    pub const LENGTH: usize = 3309;

    /// Create the signature from bytes, of which there must be exactly
    /// [`Self::LENGTH`].
    pub fn from_slice(bytes: &[u8]) -> Result<Self, KeyError> {
        exact("ML-DSA-65 signature", bytes).map(Self)
    }

    /// View this signature as a byte array.
    pub fn as_bytes(&self) -> &[u8; Self::LENGTH] {
        &self.0
    }

    /// Create the signature from its base64 encoding.
    pub fn from_base64(input: &str) -> Result<Self, KeyError> {
        Self::from_slice(&base64_decode(input)?)
    }

    /// Encode the signature as unpadded base64.
    pub fn to_base64(&self) -> String {
        base64_encode(self.as_bytes())
    }
}

impl Debug for MlDsa65Signature {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "MlDsa65Signature(sha256:{})", base64_encode(Sha256::digest(self.as_bytes())))
    }
}

/// An ML-DSA-65 secret key.
///
/// It exists in memory only and is wiped when it's dropped. It has no way out:
/// what gets stored is the Ed25519 seed it comes from.
#[derive(ZeroizeOnDrop)]
pub struct MlDsa65SecretKey {
    #[zeroize(skip)]
    public_key: MlDsa65PublicKey,
    expanded: Box<[u8; EXPANDED_LENGTH]>,
}

impl MlDsa65SecretKey {
    fn from_seed(seed: &[u8; SEED_LENGTH]) -> Self {
        let mut expanded = Box::new([0u8; EXPANDED_LENGTH]);
        let mut public_key = Box::new([0u8; MlDsa65PublicKey::LENGTH]);
        portable::generate_key_pair_mut(*seed, &mut expanded, &mut public_key);

        Self { public_key: MlDsa65PublicKey(public_key), expanded }
    }

    fn derive(ed25519_seed: &[u8; SEED_LENGTH], role: MlDsaRole) -> Self {
        let mut seed = Zeroizing::new([0u8; SEED_LENGTH]);

        #[expect(clippy::expect_used, reason = "HKDF gives up to 255 times 32 bytes")]
        Hkdf::<Sha256>::new(None, ed25519_seed)
            .expand_multi_info(&[SEED_INFO.as_bytes(), role.as_str().as_bytes()], seed.as_mut())
            .expect("32 bytes are a valid length for HKDF-SHA-256");

        Self::from_seed(&seed)
    }

    /// The public key that belongs to this secret key.
    pub const fn public_key(&self) -> &MlDsa65PublicKey {
        &self.public_key
    }

    /// Sign a message, with fresh randomness in each signature.
    pub fn sign(&self, message: &LabelledMessage) -> Result<MlDsa65Signature, SignatureError> {
        let mut randomness = Zeroizing::new([0u8; 32]);
        rng().fill_bytes(randomness.as_mut_slice());

        self.sign_bytes(message.as_bytes(), LabelledMessage::LABEL.as_bytes(), &randomness)
    }

    fn sign_bytes(
        &self,
        message: &[u8],
        context: &[u8],
        randomness: &[u8; 32],
    ) -> Result<MlDsa65Signature, SignatureError> {
        let mut signature = Box::new([0u8; MlDsa65Signature::LENGTH]);
        portable::sign_mut(&self.expanded, message, context, *randomness, &mut signature)
            .map_err(|_| SignatureError::MlDsa)?;

        Ok(MlDsa65Signature(signature))
    }
}

impl Debug for MlDsa65SecretKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlDsa65SecretKey").field("public_key", &self.public_key).finish()
    }
}

impl Ed25519SecretKey {
    /// The ML-DSA-65 key that belongs to this key in the given role.
    pub fn ml_dsa_65(&self, role: MlDsaRole) -> MlDsa65SecretKey {
        let mut seed = self.to_bytes();
        let key = MlDsa65SecretKey::derive(&seed, role);
        seed.zeroize();

        key
    }
}

impl Ed25519Keypair {
    /// The ML-DSA-65 key that belongs to this key in the given role.
    ///
    /// Keys that were imported from libolm have none, as only their expanded
    /// form exists.
    pub fn ml_dsa_65(&self, role: MlDsaRole) -> Option<MlDsa65SecretKey> {
        let mut seed = self.unexpanded_secret_key()?;
        let key = MlDsa65SecretKey::derive(&seed, role);
        seed.zeroize();

        Some(key)
    }
}

fn exact<const N: usize>(key_type: &'static str, bytes: &[u8]) -> Result<Box<[u8; N]>, KeyError> {
    let array: &[u8; N] = bytes.try_into().map_err(|_| KeyError::InvalidKeyLength {
        key_type,
        expected_length: N,
        length: bytes.len(),
    })?;

    Ok(Box::new(*array))
}

// Keep the lengths we hard-code in the wire format tied to the library's.
const _: () = {
    assert!(size_of::<MLDSA65VerificationKey>() == MlDsa65PublicKey::LENGTH);
    assert!(size_of::<MLDSA65Signature>() == MlDsa65Signature::LENGTH);
    assert!(size_of::<MLDSA65SigningKey>() == EXPANDED_LENGTH);
    // FIPS 204 allows no longer context.
    assert!(LabelledMessage::LABEL.len() <= 255);
};

// The build without vector units is the one that is tested and meant to be used, see
// .cargo/config.toml. Cargo reads that file only in this folder, so other workspaces check it for
// themselves.
#[cfg(test)]
const _: () = assert!(
    option_env!("LIBCRUX_DISABLE_SIMD128").is_some()
        && option_env!("LIBCRUX_DISABLE_SIMD256").is_some(),
    "Run cargo inside core/vodozemac, so that it finds .cargo/config.toml"
);

#[cfg(test)]
mod test {
    use ml_dsa::MlDsa65;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::*;
    use crate::olm::Account;

    const CONTEXT: &[u8] = LabelledMessage::LABEL.as_bytes();

    fn hex(value: &Value) -> Vec<u8> {
        let digits = value.as_str().unwrap().as_bytes();
        digits
            .chunks(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    fn vectors(name: &str, count: usize) -> Vec<Value> {
        let mut vectors: Value =
            serde_json::from_str(include_str!("testdata/ml_dsa_acvp.json")).unwrap();
        let Value::Array(vectors) = vectors[name].take() else { panic!("No {name}") };
        assert_eq!(vectors.len(), count);

        vectors
    }

    /// What RustCrypto says about a signature.
    fn other_accepts(key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let key = ml_dsa::VerifyingKey::<MlDsa65>::decode(&key.try_into().unwrap());
        ml_dsa::Signature::<MlDsa65>::decode(&signature.try_into().unwrap())
            .is_some_and(|signature| key.verify_with_context(message, context, &signature))
    }

    #[test]
    fn nist_key_generation() {
        for test in vectors("key_generation", 25) {
            let key = MlDsa65SecretKey::from_seed(&hex(&test["seed"]).try_into().unwrap());
            assert_eq!(key.public_key().as_bytes().as_slice(), hex(&test["pk"]));
        }
    }

    /// With and without randomness.
    #[test]
    fn nist_signing() {
        for test in vectors("signing", 9) {
            let key = MlDsa65SecretKey {
                // Signing doesn't look at it.
                public_key: MlDsa65PublicKey::from_slice(&[0; 1952]).unwrap(),
                expanded: exact("expanded", &hex(&test["sk"])).unwrap(),
            };
            let randomness =
                test.get("rnd").map_or([0; 32], |randomness| hex(randomness).try_into().unwrap());
            let signature = key
                .sign_bytes(&hex(&test["message"]), &hex(&test["context"]), &randomness)
                .unwrap();
            assert_eq!(signature.as_bytes().as_slice(), hex(&test["signature"]));
        }
    }

    /// Most of these must be refused, each for the reason given beside it.
    #[test]
    fn nist_verification() {
        let mut refused = 0;

        for test in vectors("verification", 15) {
            let [key, message, context, signature] =
                ["pk", "message", "context", "signature"].map(|name| hex(&test[name]));
            let valid = test["valid"].as_bool().unwrap();
            let ours = MlDsa65PublicKey::from_slice(&key).unwrap().verify_bytes(
                &message,
                &context,
                &MlDsa65Signature::from_slice(&signature).unwrap(),
            );

            assert_eq!(ours.is_ok(), valid, "{}", test["reason"]);
            assert_eq!(other_accepts(&key, &message, &context, &signature), valid);
            refused += usize::from(!valid);
        }

        assert_eq!(refused, 12);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        /// An unrelated implementation makes the same key and the same
        /// signature, and agrees about which signatures are valid.
        #[test]
        fn agrees_with_rustcrypto(
            seed in any::<[u8; 32]>(), field in any::<Vec<u8>>(),
            at in any::<prop::sample::Index>(), flip in any::<u8>()
        ) {
            let ours = MlDsa65SecretKey::from_seed(&seed);
            let theirs = ml_dsa::SigningKey::<MlDsa65>::from_seed(&seed.into());
            let public_key = ours.public_key();
            prop_assert_eq!(
                public_key.as_bytes().as_slice(),
                &theirs.expanded_key().verifying_key().encode()[..]
            );

            let message = LabelledMessage::new("test", &[&field]);
            let signature = ours.sign_bytes(message.as_bytes(), CONTEXT, &[0; 32]).unwrap();
            let their_signature =
                theirs.expanded_key().sign_deterministic(message.as_bytes(), CONTEXT).unwrap();
            prop_assert_eq!(signature.as_bytes().as_slice(), &their_signature.encode()[..]);

            let mut bytes = ours.sign(&message).unwrap().as_bytes().to_vec();
            prop_assert!(other_accepts(public_key.as_bytes(), message.as_bytes(), CONTEXT, &bytes));
            let at = at.index(bytes.len());
            bytes[at] ^= flip;
            let signature = MlDsa65Signature::from_slice(&bytes).unwrap();
            let accepted = public_key.verify(&message, &signature).is_ok();
            prop_assert_eq!(accepted, flip == 0);
            prop_assert_eq!(
                accepted,
                other_accepts(public_key.as_bytes(), message.as_bytes(), CONTEXT, &bytes)
            );
        }

        /// Any bytes of the right number are taken as a key and as a signature.
        /// They verify nothing, and nothing panics.
        #[test]
        fn nonsense_is_refused(
            key in prop::collection::vec(any::<u8>(), 1952),
            signature in prop::collection::vec(any::<u8>(), 3309),
            hints in prop::collection::vec(0u8..60, 61)
        ) {
            let message = LabelledMessage::new("test", &[]);
            let key = MlDsa65PublicKey::from_slice(&key).unwrap();
            let mut signature = signature;
            // Hints that are mostly in order, so that the check goes on past them.
            signature[3248..].copy_from_slice(&hints);
            prop_assert!(!other_accepts(key.as_bytes(), message.as_bytes(), CONTEXT, &signature));
            let signature = MlDsa65Signature::from_slice(&signature).unwrap();
            prop_assert!(key.verify(&message, &signature).is_err());
        }
    }

    #[test]
    fn each_signature_is_different_and_only_for_its_message() {
        let key = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Device);
        let message = LabelledMessage::new("test", &[b"one"]);
        let signature = key.sign(&message).unwrap();
        assert_ne!(signature, key.sign(&message).unwrap());
        key.public_key().verify(&message, &signature).unwrap();

        for other in [
            LabelledMessage::new("other", &[b"one"]),
            LabelledMessage::new("test", &[b"two"]),
            LabelledMessage::new("test", &[b"one", b""]),
        ] {
            assert!(key.public_key().verify(&other, &signature).is_err());
        }

        // The label is the context as well, so a signature without it is no use here.
        let bare = key.sign_bytes(message.as_bytes(), b"", &[0; 32]).unwrap();
        assert!(key.public_key().verify(&message, &bare).is_err());

        let other = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Device);
        assert!(other.public_key().verify(&message, &signature).is_err());
    }

    #[test]
    fn different_parts_never_give_the_same_message() {
        let messages: [(&str, &[&[u8]]); 7] = [
            ("ab", &[]),
            ("a", &[b"b"]),
            ("", &[b"ab"]),
            ("a", &[b"b", b""]),
            ("a", &[b"", b"b"]),
            ("a", &[b"\0\0\0\x01b"]),
            ("a", &[]),
        ];
        let all: std::collections::HashSet<_> = messages
            .iter()
            .map(|(purpose, fields)| LabelledMessage::new(purpose, fields).as_bytes().to_vec())
            .collect();
        assert_eq!(all.len(), messages.len());
        assert!(all.iter().all(|m| m.starts_with(b"io.github.orion2809.nacre/signature/1\0")));
    }

    #[test]
    fn the_role_decides_the_key() {
        let ed25519 = Ed25519SecretKey::new();
        let [master, self_signing, device] =
            [MlDsaRole::Master, MlDsaRole::SelfSigning, MlDsaRole::Device]
                .map(|role| ed25519.ml_dsa_65(role).public_key().clone());
        assert!(master != self_signing && self_signing != device && device != master);
        assert_eq!(&master, ed25519.ml_dsa_65(MlDsaRole::Master).public_key());
    }

    #[test]
    fn an_account_keeps_its_key() {
        let account = Account::new();
        let key = account.ml_dsa_65_key().unwrap();
        let restored = Account::from_pickle(account.pickle());
        assert_eq!(key.public_key(), restored.ml_dsa_65_key().unwrap().public_key());
    }

    #[cfg(feature = "libolm-compat")]
    #[test]
    fn an_expanded_key_has_no_ml_dsa_key() {
        let keypair = Ed25519Keypair::from_expanded_key(&[1; 64]).unwrap();
        assert!(keypair.ml_dsa_65(MlDsaRole::Device).is_none());
    }

    #[test]
    fn lengths_are_strict() {
        let key = Ed25519SecretKey::new().ml_dsa_65(MlDsaRole::Master);
        let public_key = key.public_key();
        assert_eq!(&MlDsa65PublicKey::from_base64(&public_key.to_base64()).unwrap(), public_key);
        let json = serde_json::to_string(public_key).unwrap();
        assert_eq!(&serde_json::from_str::<MlDsa65PublicKey>(&json).unwrap(), public_key);

        let signature = key.sign(&LabelledMessage::new("test", &[])).unwrap();
        assert_eq!(MlDsa65Signature::from_base64(&signature.to_base64()).unwrap(), signature);

        for length in [0, 1951, 1953, 3308, 3310] {
            let bytes = vec![0; length];
            assert!(matches!(
                MlDsa65PublicKey::from_slice(&bytes),
                Err(KeyError::InvalidKeyLength { .. })
            ));
            assert!(matches!(
                MlDsa65Signature::from_slice(&bytes),
                Err(KeyError::InvalidKeyLength { .. })
            ));
        }

        // The debug output has neither kilobytes nor the secret.
        for text in [format!("{key:?}"), format!("{signature:?}")] {
            assert!(text.len() < 150 && text.contains("sha256"), "{text}");
        }
    }

    /// Fixed values for how keys are derived and messages are put together.
    /// `contrib/check_ml_dsa_vectors.py` recomputes them without this code.
    fn own_vectors() -> Value {
        let seed: [u8; 32] = std::array::from_fn(|i| i as u8);
        let ed25519 = Ed25519SecretKey::from_slice(&seed);
        let fields: [&[u8]; 3] = [b"@alice:example.org", b"", &[0xff; 5]];
        let message = LabelledMessage::new("test", &fields);
        let keys: serde_json::Map<_, _> =
            [MlDsaRole::Master, MlDsaRole::SelfSigning, MlDsaRole::Device]
                .into_iter()
                .map(|role| {
                    let key = ed25519.ml_dsa_65(role);
                    let signature = key.sign_bytes(message.as_bytes(), CONTEXT, &[0; 32]).unwrap();
                    let values = json!({
                        "public_key": key.public_key().to_base64(),
                        "signature": signature.to_base64(),
                    });
                    (role.as_str().to_owned(), values)
                })
                .collect();

        json!({
            "ed25519_seed": base64_encode(seed),
            "keys": keys,
            "purpose": "test",
            "fields": fields.map(base64_encode),
            "message": base64_encode(message.as_bytes()),
        })
    }

    #[test]
    fn own_vectors_stay_as_they_are() {
        let stored: Value =
            serde_json::from_str(include_str!("testdata/ml_dsa_nacre.json")).unwrap();
        assert_eq!(own_vectors(), stored);
    }

    /// Run by hand to make the file anew. That is only right together with a
    /// new version in the label or in the derivation's name.
    #[test]
    #[ignore = "writes a file"]
    fn write_own_vectors() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/types/testdata/ml_dsa_nacre.json");
        let vectors = serde_json::to_string_pretty(&own_vectors()).unwrap();
        std::fs::write(path, vectors + "\n").unwrap();
    }
}
