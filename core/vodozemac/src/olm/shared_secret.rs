// Copyright 2021 Damir Jelić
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

//! A 3DH implementation following the Olm [spec].
//!
//! The setup takes four Curve25519 inputs: Identity keys for Alice and Bob,
//! (Ia, Ib), and one-time keys for Alice and Bob (Ea, Eb).
//!
//! A shared secret S is generated via Triple Diffie-Hellman using the above
//! inputs. The initial 256-bit root key R0 and a 256-bit chain key C0,0 are
//! derived from the shared secret using an HMAC-based Key Derivation Function
//! with SHA-256 as the hash function (HKDF-SHA-256), the default salt and
//! "OLM_ROOT" as the info.
//!
//! ```text
//!     S = ECDH(Ia, Eb) || ECDH(Ea, Ib) || ECDH(Ea, Eb)
//!
//!     R0, C0,0 = HKDF(0, S, "OLM_ROOT", 64)
//! ```
//!
//! # Olm version 3
//!
//! Version 3 adds an ML-KEM-1024 encapsulation to the three Diffie-Hellman
//! operations, in the way [PQXDH] does. The receiver publishes an ML-KEM key
//! `Kb` next to `Eb`, both covered by one signature. The sender encapsulates to
//! it, which gives a shared secret `SS` and a ciphertext `CT`.
//!
//! ```text
//!     T = SHA-256(PROTOCOL || "_SETUP" || Ia || Ib || Ea || Eb || Kb || CT)
//!
//!     R0, C0,0 = HKDF(0^32, FF^32 || S || SS, PROTOCOL || "_ROOT" || T, 64)
//! ```
//!
//! Every input has a fixed length. An attacker has to break both X25519 and
//! ML-KEM-1024 to learn the output.
//!
//! [PQXDH]: https://signal.org/docs/specifications/pqxdh/
//! [spec]: https://gitlab.matrix.org/matrix-org/olm/-/blob/master/docs/olm.md#initial-setup

use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::SharedSecret;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{
    Curve25519PublicKey as PublicKey, MlKem1024PublicKey,
    types::{Curve25519SecretKey as StaticSecret, KemSharedSecret, MlKem1024Ciphertext},
};

/// Names the version 3 protocol and everything it's built from. Prefixes every
/// derivation, so no version 3 key can equal a key of another version.
pub(super) const V3_PROTOCOL: &[u8] = b"OLM_V3_CURVE25519_SHA-256_ML-KEM-1024_ML-KEM-768";

#[derive(Zeroize, ZeroizeOnDrop)]
pub(super) struct Shared3DHSecret(Box<[u8; 96]>, Option<KemSetup>);

#[derive(Zeroize, ZeroizeOnDrop)]
pub(super) struct RemoteShared3DHSecret(Box<[u8; 96]>, Option<KemSetup>);

/// The post-quantum half of a version 3 session setup.
#[derive(Zeroize, ZeroizeOnDrop)]
pub(super) struct KemSetup {
    shared_secret: KemSharedSecret,
    transcript: [u8; 32],
}

/// The public values both sides see during a version 3 session setup.
pub(super) struct SetupTranscript<'a> {
    /// The identity key of the side that starts the session.
    pub initiator_identity_key: &'a PublicKey,
    pub responder_identity_key: &'a PublicKey,
    pub base_key: &'a PublicKey,
    pub one_time_key: &'a PublicKey,
    pub kem_key: &'a MlKem1024PublicKey,
    pub kem_ciphertext: &'a MlKem1024Ciphertext,
}

impl SetupTranscript<'_> {
    fn digest(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(V3_PROTOCOL)
            .chain_update(b"_SETUP")
            .chain_update(self.initiator_identity_key.as_bytes())
            .chain_update(self.responder_identity_key.as_bytes())
            .chain_update(self.base_key.as_bytes())
            .chain_update(self.one_time_key.as_bytes())
            .chain_update(self.kem_key.as_bytes())
            .chain_update(self.kem_ciphertext.as_bytes())
            .finalize()
            .into()
    }
}

impl KemSetup {
    pub(super) fn new(shared_secret: KemSharedSecret, transcript: &SetupTranscript<'_>) -> Self {
        Self { shared_secret, transcript: transcript.digest() }
    }
}

fn expand_hybrid(dh_secret: &[u8; 96], kem: &KemSetup) -> (Box<[u8; 32]>, Box<[u8; 32]>) {
    let mut input = Zeroizing::new([0xFFu8; 32 + 96 + 32]);
    input[32..128].copy_from_slice(dh_secret);
    input[128..].copy_from_slice(kem.shared_secret.as_bytes());

    let hkdf: Hkdf<Sha256> = Hkdf::new(Some(&[0u8; 32]), input.as_slice());
    let mut expanded_keys = Zeroizing::new([0u8; 64]);

    #[expect(
        clippy::expect_used,
        reason = "HKDF-SHA256 can expand up to 8160 bytes and we request 64"
    )]
    hkdf.expand_multi_info(
        &[V3_PROTOCOL, b"_ROOT", kem.transcript.as_slice()],
        expanded_keys.as_mut_slice(),
    )
    .expect("We should be able to expand the hybrid shared secret into the Olm root");

    let mut root_key = Box::new([0u8; 32]);
    let mut chain_key = Box::new([0u8; 32]);
    root_key.copy_from_slice(&expanded_keys[..32]);
    chain_key.copy_from_slice(&expanded_keys[32..]);

    (root_key, chain_key)
}

fn expand(shared_secret: &[u8; 96]) -> (Box<[u8; 32]>, Box<[u8; 32]>) {
    let hkdf: Hkdf<Sha256> = Hkdf::new(Some(&[0]), shared_secret);
    let mut root_key = Box::new([0u8; 32]);
    let mut chain_key = Box::new([0u8; 32]);

    let mut expanded_keys = [0u8; 64];

    #[expect(
        clippy::expect_used,
        reason = "HKDF-SHA256 can expand up to 8160 bytes and we request 64"
    )]
    hkdf.expand(b"OLM_ROOT", &mut expanded_keys)
        .expect("We should be able to expand the shared 3DH secret into the Olm root");

    root_key.copy_from_slice(&expanded_keys[0..32]);
    chain_key.copy_from_slice(&expanded_keys[32..64]);

    expanded_keys.zeroize();

    (root_key, chain_key)
}

fn merge_secrets(
    first_secret: SharedSecret,
    second_secret: SharedSecret,
    third_secret: SharedSecret,
) -> Box<[u8; 96]> {
    let mut secret = Box::new([0u8; 96]);

    secret[0..32].copy_from_slice(first_secret.as_bytes());
    secret[32..64].copy_from_slice(second_secret.as_bytes());
    secret[64..96].copy_from_slice(third_secret.as_bytes());

    secret
}

impl RemoteShared3DHSecret {
    pub(crate) fn new(
        identity_key: &StaticSecret,
        one_time_key: &StaticSecret,
        remote_identity_key: &PublicKey,
        remote_one_time_key: &PublicKey,
    ) -> Option<Self> {
        let first_secret = one_time_key.diffie_hellman(remote_identity_key)?;
        let second_secret = identity_key.diffie_hellman(remote_one_time_key)?;
        let third_secret = one_time_key.diffie_hellman(remote_one_time_key)?;

        Some(Self(merge_secrets(first_secret, second_secret, third_secret), None))
    }

    /// Mix the result of an ML-KEM-1024 encapsulation into the secret, turning
    /// it into a version 3 secret.
    pub(super) fn with_kem(mut self, kem: KemSetup) -> Self {
        self.1 = Some(kem);
        self
    }

    pub(super) fn expand(self) -> (Box<[u8; 32]>, Box<[u8; 32]>) {
        match &self.1 {
            Some(kem) => expand_hybrid(&self.0, kem),
            None => expand(&self.0),
        }
    }
}

impl Shared3DHSecret {
    pub(crate) fn new(
        identity_key: &StaticSecret,
        one_time_key: &StaticSecret,
        remote_identity_key: &PublicKey,
        remote_one_time_key: &PublicKey,
    ) -> Option<Self> {
        let first_secret = identity_key.diffie_hellman(remote_one_time_key)?;
        let second_secret = one_time_key.diffie_hellman(remote_identity_key)?;
        let third_secret = one_time_key.diffie_hellman(remote_one_time_key)?;

        Some(Self(merge_secrets(first_secret, second_secret, third_secret), None))
    }

    /// Mix the result of an ML-KEM-1024 encapsulation into the secret, turning
    /// it into a version 3 secret.
    pub(super) fn with_kem(mut self, kem: KemSetup) -> Self {
        self.1 = Some(kem);
        self
    }

    pub(super) const fn is_hybrid(&self) -> bool {
        self.1.is_some()
    }

    pub(super) fn expand(self) -> (Box<[u8; 32]>, Box<[u8; 32]>) {
        match &self.1 {
            Some(kem) => expand_hybrid(&self.0, kem),
            None => expand(&self.0),
        }
    }
}

#[cfg(test)]
mod test {
    use super::{RemoteShared3DHSecret, Shared3DHSecret};
    use crate::{Curve25519PublicKey as PublicKey, types::Curve25519SecretKey as StaticSecret};

    #[test]
    fn triple_diffie_hellman() {
        let alice_identity = StaticSecret::new();
        let alice_one_time = StaticSecret::new();

        let bob_identity = StaticSecret::new();
        let bob_one_time = StaticSecret::new();

        let alice_secret = Shared3DHSecret::new(
            &alice_identity,
            &alice_one_time,
            &PublicKey::from(&bob_identity),
            &PublicKey::from(&bob_one_time),
        )
        .unwrap();

        let bob_secret = RemoteShared3DHSecret::new(
            &bob_identity,
            &bob_one_time,
            &PublicKey::from(&alice_identity),
            &PublicKey::from(&alice_one_time),
        )
        .unwrap();

        assert_eq!(alice_secret.0, bob_secret.0);

        let alice_result = alice_secret.expand();
        let bob_result = bob_secret.expand();

        assert_eq!(alice_result, bob_result);
    }

    #[test]
    fn triple_diffie_hellman_non_contributory_key() {
        let alice_identity = StaticSecret::new();
        let alice_one_time = StaticSecret::new();

        let bob_identity = StaticSecret::new();
        let bob_one_time = StaticSecret::new();

        let non_contributory_key = PublicKey::from_bytes([0u8; 32]);

        let alice_secret = Shared3DHSecret::new(
            &alice_identity,
            &alice_one_time,
            &PublicKey::from(&bob_identity),
            // Passing a non-contributory key as the remote one-time key, i.e.
            // Bob's one-time key.
            &non_contributory_key,
        );

        assert!(
            alice_secret.is_none(),
            "We should reject shared secrets that are made from non-contributory keys"
        );

        let bob_secret = RemoteShared3DHSecret::new(
            &bob_identity,
            &bob_one_time,
            // Passing a non-contributory key as the remote identity key, i.e.
            // Alice's identity key.
            &non_contributory_key,
            &PublicKey::from(&alice_one_time),
        );

        assert!(
            bob_secret.is_none(),
            "We should reject shared secrets that are made from non-contributory keys"
        );
    }

    /// Every input of the version 3 setup matters: with any one of them
    /// changed the two sides no longer agree. In particular neither the
    /// Curve25519 nor the ML-KEM half is there for show.
    #[test]
    fn hybrid_setup_depends_on_everything() {
        use super::{KemSetup, SetupTranscript};
        use crate::types::MlKem1024SecretKey;

        let keys: [PublicKey; 5] = std::array::from_fn(|i| PublicKey::from_bytes([i as u8; 32]));
        let kem_key = MlKem1024SecretKey::from_seed([1; 64]).public_key();
        let other_kem_key = MlKem1024SecretKey::from_seed([2; 64]).public_key();
        let (ciphertext, _) = kem_key.encapsulate_with([3; 32]);
        let (other_ciphertext, _) = kem_key.encapsulate_with([4; 32]);

        // Which input to change, 0 for none.
        let derive = |change: usize| {
            let pick = |i: usize| if change == i { &keys[4] } else { &keys[i - 1] };
            let transcript = SetupTranscript {
                initiator_identity_key: pick(1),
                responder_identity_key: pick(2),
                base_key: pick(3),
                one_time_key: pick(4),
                kem_key: if change == 5 { &other_kem_key } else { &kem_key },
                kem_ciphertext: if change == 6 { &other_ciphertext } else { &ciphertext },
            };
            // The secret inside doesn't follow the ciphertext here, to look at
            // the transcript and the secret separately.
            let (_, kem_secret) = kem_key.encapsulate_with([if change == 7 { 9 } else { 3 }; 32]);
            let mut dh_secret = Box::new([5u8; 96]);
            if change >= 8 {
                dh_secret[(change - 8) * 32] ^= 1;
            }

            Shared3DHSecret(dh_secret, None)
                .with_kem(KemSetup::new(kem_secret, &transcript))
                .expand()
        };

        let outputs: std::collections::HashSet<_> = (0..=10).map(derive).collect();
        assert_eq!(outputs.len(), 11);
        assert_eq!(derive(0), derive(0));
        let (root_key, chain_key) = derive(0);
        assert_ne!(root_key, chain_key);
        assert_ne!(derive(0), Shared3DHSecret(Box::new([5u8; 96]), None).expand());
    }
}
