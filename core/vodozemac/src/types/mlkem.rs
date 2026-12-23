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

//! ML-KEM (FIPS 203) key types used by Olm version 3.
//!
//! The arithmetic comes from `libcrux-ml-kem`. We always call its portable
//! implementation: it is the one most of the crate's machine-checked proofs
//! cover, while the NEON code that phones would otherwise pick has almost
//! none.
//!
//! Secret keys are kept as their 64-byte FIPS 203 seed and expanded when they
//! are used.

use std::fmt::{Debug, Formatter};

use libcrux_ml_kem::{mlkem768, mlkem1024};
use rand::{Rng, rng};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::KeyError;
use crate::utilities::{base64_decode, base64_encode};

const SEED_LENGTH: usize = 64;
const SHARED_SECRET_LENGTH: usize = 32;

/// The secret two parties share after an encapsulation.
#[derive(Zeroize, ZeroizeOnDrop)]
pub(crate) struct KemSharedSecret(Box<[u8; SHARED_SECRET_LENGTH]>);

impl KemSharedSecret {
    fn new(mut bytes: [u8; SHARED_SECRET_LENGTH]) -> Self {
        let mut inner = Box::new([0u8; SHARED_SECRET_LENGTH]);
        inner.copy_from_slice(&bytes);
        bytes.zeroize();

        Self(inner)
    }

    pub(crate) fn as_bytes(&self) -> &[u8; SHARED_SECRET_LENGTH] {
        &self.0
    }
}

fn random_bytes<const N: usize>() -> Zeroizing<[u8; N]> {
    let mut bytes = Zeroizing::new([0u8; N]);
    rng().fill_bytes(bytes.as_mut_slice());

    bytes
}

macro_rules! kem {
    (
        $module:ident, $name:literal, $public:ident, $secret:ident, $ciphertext:ident,
        $public_length:literal, $ciphertext_length:literal
    ) => {
        #[doc = concat!("A validated ", $name, " public (encapsulation) key.")]
        #[derive(Clone, PartialEq, Eq, Hash)]
        pub struct $public(Box<[u8; $public_length]>);

        impl $public {
            #[doc = concat!("The number of bytes a ", $name, " public key has.")]
            pub const LENGTH: usize = $public_length;

            /// Create the key from bytes.
            ///
            /// Fails if the length is wrong or if the key doesn't pass the
            /// modulus check FIPS 203 requires before encapsulation.
            pub fn from_slice(bytes: &[u8]) -> Result<Self, KeyError> {
                let array: [u8; $public_length] =
                    bytes.try_into().map_err(|_| KeyError::InvalidKeyLength {
                        key_type: $name,
                        expected_length: $public_length,
                        length: bytes.len(),
                    })?;

                if libcrux_ml_kem::$module::portable::validate_public_key(&(&array).into()) {
                    Ok(Self(Box::new(array)))
                } else {
                    Err(KeyError::InvalidKemKey($name))
                }
            }

            /// View this key as a byte array.
            pub fn as_bytes(&self) -> &[u8; $public_length] {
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

            /// Create a fresh shared secret only the owner of the secret key
            /// can recover, and the ciphertext to send them.
            pub(crate) fn encapsulate(&self) -> ($ciphertext, KemSharedSecret) {
                self.encapsulate_with(*random_bytes())
            }

            pub(crate) fn encapsulate_with(
                &self,
                randomness: [u8; SHARED_SECRET_LENGTH],
            ) -> ($ciphertext, KemSharedSecret) {
                let key = self.0.as_ref().into();
                let (ciphertext, shared_secret) =
                    libcrux_ml_kem::$module::portable::encapsulate(&key, randomness);

                ($ciphertext(Box::new(*ciphertext.as_slice())), KemSharedSecret::new(shared_secret))
            }
        }

        impl Debug for $public {
            fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                // The full key is over a kilobyte, a digest identifies it.
                let digest = Sha256::digest(self.as_bytes());
                write!(f, "{}(sha256:{})", stringify!($public), base64_encode(digest))
            }
        }

        impl Serialize for $public {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.to_base64())
            }
        }

        impl<'de> Deserialize<'de> for $public {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let key = String::deserialize(deserializer)?;
                Self::from_base64(&key).map_err(serde::de::Error::custom)
            }
        }

        #[doc = concat!("The seed of a ", $name, " key pair.")]
        #[derive(Clone, Zeroize, ZeroizeOnDrop)]
        pub(crate) struct $secret(Box<[u8; SEED_LENGTH]>);

        impl $secret {
            pub(crate) fn new() -> Self {
                Self(Box::new(*random_bytes()))
            }

            #[cfg(test)]
            pub(crate) fn from_seed(seed: [u8; SEED_LENGTH]) -> Self {
                Self(Box::new(seed))
            }

            pub(crate) fn public_key(&self) -> $public {
                let pair = libcrux_ml_kem::$module::portable::generate_key_pair(*self.0);
                $public(Box::new(*pair.pk()))
            }

            /// Recover the shared secret.
            ///
            /// ML-KEM never reports a failure here. A ciphertext that wasn't
            /// made for this key gives an unrelated secret, so the caller must
            /// authenticate something under the result before trusting it.
            pub(crate) fn decapsulate(&self, ciphertext: &$ciphertext) -> KemSharedSecret {
                let pair = libcrux_ml_kem::$module::portable::generate_key_pair(*self.0);
                let ciphertext = ciphertext.0.as_ref().into();

                KemSharedSecret::new(libcrux_ml_kem::$module::portable::decapsulate(
                    pair.private_key(),
                    &ciphertext,
                ))
            }
        }

        impl Serialize for $secret {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                Zeroizing::new(base64_encode(self.0.as_slice())).serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $secret {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let encoded = Zeroizing::new(String::deserialize(deserializer)?);
                let bytes = Zeroizing::new(
                    base64_decode(encoded.as_str()).map_err(serde::de::Error::custom)?,
                );

                if bytes.len() != SEED_LENGTH {
                    return Err(serde::de::Error::invalid_length(bytes.len(), &"64 bytes"));
                }

                let mut seed = Box::new([0u8; SEED_LENGTH]);
                seed.copy_from_slice(&bytes);

                Ok(Self(seed))
            }
        }

        #[doc = concat!("A ", $name, " ciphertext.")]
        #[derive(Clone, PartialEq, Eq)]
        pub(crate) struct $ciphertext(Box<[u8; $ciphertext_length]>);

        impl $ciphertext {
            pub(crate) fn from_slice(bytes: &[u8]) -> Result<Self, KeyError> {
                let array: [u8; $ciphertext_length] =
                    bytes.try_into().map_err(|_| KeyError::InvalidKeyLength {
                        key_type: concat!($name, " ciphertext"),
                        expected_length: $ciphertext_length,
                        length: bytes.len(),
                    })?;

                Ok(Self(Box::new(array)))
            }

            pub(crate) fn as_bytes(&self) -> &[u8; $ciphertext_length] {
                &self.0
            }
        }

        impl Debug for $ciphertext {
            fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                let digest = Sha256::digest(self.as_bytes());
                write!(f, "{}(sha256:{})", stringify!($ciphertext), base64_encode(digest))
            }
        }

        impl Serialize for $ciphertext {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&base64_encode(self.as_bytes()))
            }
        }

        impl<'de> Deserialize<'de> for $ciphertext {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let encoded = String::deserialize(deserializer)?;
                let bytes = base64_decode(encoded).map_err(serde::de::Error::custom)?;
                Self::from_slice(&bytes).map_err(serde::de::Error::custom)
            }
        }
    };
}

kem!(
    mlkem1024,
    "ML-KEM-1024",
    MlKem1024PublicKey,
    MlKem1024SecretKey,
    MlKem1024Ciphertext,
    1568,
    1568
);
kem!(mlkem768, "ML-KEM-768", MlKem768PublicKey, MlKem768SecretKey, MlKem768Ciphertext, 1184, 1088);

impl MlKem1024Ciphertext {
    /// The digest that goes into the session ID.
    pub(crate) fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.as_bytes()).into()
    }
}

// Keep the lengths we hard-code in the wire format tied to the library's.
const _: () = {
    assert!(size_of::<mlkem1024::MlKem1024PublicKey>() == MlKem1024PublicKey::LENGTH);
    assert!(size_of::<mlkem768::MlKem768PublicKey>() == MlKem768PublicKey::LENGTH);
};

#[cfg(test)]
mod test {
    use ml_kem::{
        FromSeed, KeyExport, TryKeyInit,
        kem::{Decapsulate, Kem},
    };
    use proptest::prelude::*;
    use serde_json::Value;

    use super::*;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("testdata/ml_kem_acvp.json")).unwrap()
    }

    fn hex(value: &Value) -> Vec<u8> {
        let digits = value.as_str().unwrap().as_bytes();
        digits
            .chunks(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    macro_rules! kem_tests {
        ($module:ident, $name:literal, $other:ident, $public:ident, $secret:ident, $ciphertext:ident) => {
            mod $module {
                use super::*;

                #[test]
                fn nist_key_generation() {
                    let vectors = vectors();
                    let tests = vectors[$name]["key_generation"].as_array().unwrap();
                    assert_eq!(tests.len(), 25);
                    for test in tests {
                        let seed = [hex(&test["d"]), hex(&test["z"])].concat();
                        let key = $secret::from_seed(seed.try_into().unwrap());
                        assert_eq!(key.public_key().as_bytes().as_slice(), hex(&test["ek"]));
                    }
                }

                #[test]
                fn nist_encapsulation() {
                    let vectors = vectors();
                    let tests = vectors[$name]["encapsulation"].as_array().unwrap();
                    assert_eq!(tests.len(), 25);
                    for test in tests {
                        let key = $public::from_slice(&hex(&test["ek"])).unwrap();
                        let (c, k) = key.encapsulate_with(hex(&test["m"]).try_into().unwrap());
                        assert_eq!(c.as_bytes().as_slice(), hex(&test["c"]));
                        assert_eq!(k.as_bytes().as_slice(), hex(&test["k"]));
                    }
                }

                /// Includes ciphertexts that were tampered with, which have to
                /// give the implicit rejection value.
                #[test]
                fn nist_decapsulation() {
                    let vectors = vectors();
                    let group = &vectors[$name]["decapsulation"];
                    let key = hex(&group["dk"]).as_slice().try_into().unwrap();
                    let tests = group["tests"].as_array().unwrap();
                    assert_eq!(tests.len(), 10);
                    for test in tests {
                        let ciphertext = hex(&test["c"]).as_slice().try_into().unwrap();
                        let secret =
                            libcrux_ml_kem::$module::portable::decapsulate(&key, &ciphertext);
                        assert_eq!(secret.as_slice(), hex(&test["k"]));
                    }
                }

                #[test]
                fn unreduced_keys_are_refused() {
                    // The first coefficient is 3329, the modulus itself.
                    let mut bytes = $secret::new().public_key().as_bytes().to_vec();
                    bytes[0] = 0x01;
                    bytes[1] = (bytes[1] & 0xF0) | 0x0D;
                    assert!(matches!($public::from_slice(&bytes), Err(KeyError::InvalidKemKey(_))));
                    assert!(matches!(
                        $public::from_slice(&bytes[1..]),
                        Err(KeyError::InvalidKeyLength { .. })
                    ));
                }

                proptest! {
                    #![proptest_config(ProptestConfig::with_cases(24))]

                    /// An unrelated implementation agrees with ours, also about
                    /// ciphertexts that aren't valid.
                    #[test]
                    fn agrees_with_rustcrypto(
                        d in any::<[u8; 32]>(), z in any::<[u8; 32]>(), m in any::<[u8; 32]>(),
                        at in any::<prop::sample::Index>(), flip in any::<u8>()
                    ) {
                        let seed: [u8; 64] = [d, z].concat().try_into().unwrap();
                        let ours = $secret::from_seed(seed);
                        let (theirs, their_public) = ml_kem::$other::from_seed(&seed.into());
                        let our_public = ours.public_key();
                        prop_assert_eq!(
                            our_public.as_bytes().as_slice(), &their_public.to_bytes()[..]
                        );

                        let (ciphertext, secret) = ours.public_key().encapsulate_with(m);
                        let (their_ciphertext, their_secret) =
                            their_public.encapsulate_deterministic(&m.into());
                        prop_assert_eq!(ciphertext.as_bytes().as_slice(), &their_ciphertext[..]);
                        prop_assert_eq!(secret.as_bytes().as_slice(), &their_secret[..]);

                        let mut bytes = ciphertext.as_bytes().to_vec();
                        let at = at.index(bytes.len());
                        bytes[at] ^= flip;
                        let ciphertext = $ciphertext::from_slice(&bytes).unwrap();
                        let their_ciphertext = bytes.as_slice().try_into().unwrap();
                        let secret = ours.decapsulate(&ciphertext);
                        prop_assert_eq!(
                            secret.as_bytes().as_slice(),
                            &theirs.decapsulate(&their_ciphertext)[..]
                        );
                        prop_assert_eq!(flip == 0, secret.as_bytes()[..] == their_secret[..]);
                    }

                    /// Both also agree about which public keys are valid.
                    #[test]
                    fn agrees_about_key_validity(
                        at in any::<prop::sample::Index>(), byte in any::<u8>()
                    ) {
                        let mut bytes = $secret::new().public_key().as_bytes().to_vec();
                        let at = at.index(bytes.len());
                        bytes[at] = byte;
                        let theirs = <ml_kem::$other as Kem>::EncapsulationKey::new_from_slice(&bytes);
                        prop_assert_eq!($public::from_slice(&bytes).is_ok(), theirs.is_ok());
                    }
                }

                #[test]
                fn serialization() {
                    let secret = $secret::new();
                    let json = serde_json::to_string(&secret).unwrap();
                    let restored: $secret = serde_json::from_str(&json).unwrap();
                    assert!(restored.public_key() == secret.public_key());

                    let public = secret.public_key();
                    let json = serde_json::to_string(&public).unwrap();
                    assert!(serde_json::from_str::<$public>(&json).unwrap() == public);
                    // The debug output has neither the key nor kilobytes.
                    assert!(format!("{public:?}").len() < 100);
                }
            }
        };
    }

    kem_tests!(
        mlkem768,
        "ML-KEM-768",
        MlKem768,
        MlKem768PublicKey,
        MlKem768SecretKey,
        MlKem768Ciphertext
    );
    kem_tests!(
        mlkem1024,
        "ML-KEM-1024",
        MlKem1024,
        MlKem1024PublicKey,
        MlKem1024SecretKey,
        MlKem1024Ciphertext
    );
}
