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

use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{
    chain_key::{ChainKey, RemoteChainKey},
    ratchet::{KemRatchetKey, RatchetKey, RatchetPublicKey, RemoteRatchetKey},
};
use crate::{
    MlKem768PublicKey,
    olm::{messages::KemRatchetHeader, shared_secret::V3_PROTOCOL},
    types::{KemSharedSecret, MlKem768Ciphertext},
};

const ADVANCEMENT_SEED: &[u8; 11] = b"OLM_RATCHET";

/// A root key for one of our own sender chains.
///
/// A new root key `R`<sub>`i`</sub> is calculated each time the conversation
/// changes direction, based on the previous root key `R`<sub>`i-1`</sub> and
/// the previous and new [ratchet keys](RatchetKey) `T`<sub>`i-1`</sub>,
/// `T`<sub>`i`</sub>. It is used only to calculate the *next* root key
/// `R`<sub>`i+1`</sub> and [chain key](ChainKey) `C`<sub>`i+1`</sub>.
///
/// This struct holds the root key corresponding to chains where we are the
/// sender. See also [`RemoteRootKey`].
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(transparent)]
pub(crate) struct RootKey {
    pub key: Box<[u8; 32]>,
}

/// A root key for one of the other side's sender chains.
///
/// See [`RootKey`] for information on root keys. This struct holds the root key
/// corresponding to chains where the other side is the sender.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub(crate) struct RemoteRootKey {
    pub key: Box<[u8; 32]>,
}

fn kdf(
    root_key: &[u8; 32],
    ratchet_key: &RatchetKey,
    remote_ratchet_key: &RemoteRatchetKey,
) -> Option<Box<Zeroizing<[u8; 64]>>> {
    let shared_secret = ratchet_key.diffie_hellman(remote_ratchet_key)?;
    let hkdf: Hkdf<Sha256> = Hkdf::new(Some(root_key.as_ref()), shared_secret.as_bytes());
    let mut output = Box::new(Zeroizing::new([0u8; 64]));

    #[expect(
        clippy::expect_used,
        reason = "HKDF-SHA256 can expand up to 8160 bytes and we request 64"
    )]
    hkdf.expand(ADVANCEMENT_SEED, output.as_mut_slice())
        .expect("We should be able to expand the shared secret.");

    Some(output)
}

type Key = Box<[u8; 32]>;

/// The public values that identify one step of the version 3 ratchet.
struct RatchetTranscript<'a> {
    previous_ratchet_key: &'a [u8; 32],
    ratchet_key: &'a [u8; 32],
    previous_kem_key: &'a MlKem768PublicKey,
    kem_ciphertext: &'a MlKem768Ciphertext,
    kem_key: &'a MlKem768PublicKey,
}

impl RatchetTranscript<'_> {
    fn digest(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(V3_PROTOCOL)
            .chain_update(b"_STEP")
            .chain_update(self.previous_ratchet_key)
            .chain_update(self.ratchet_key)
            .chain_update(self.previous_kem_key.as_bytes())
            .chain_update(self.kem_ciphertext.as_bytes())
            .chain_update(self.kem_key.as_bytes())
            .finalize()
            .into()
    }
}

/// The version 3 ratchet step.
///
/// ```text
///     H = SHA-256(PROTOCOL || "_STEP" || T[i-1] || T[i] || K[i-1] || CT[i] || K[i])
///
///     R[i], C[i,0] = HKDF(R[i-1], ECDH(T[i-1], T[i]) || SS[i], PROTOCOL || "_RATCHET" || H, 64)
/// ```
fn hybrid_kdf(
    root_key: &[u8; 32],
    ratchet_key: &RatchetKey,
    remote_ratchet_key: &RemoteRatchetKey,
    kem_secret: &KemSharedSecret,
    transcript: &RatchetTranscript<'_>,
) -> Option<(Key, Key)> {
    let dh_secret = ratchet_key.diffie_hellman(remote_ratchet_key)?;

    let mut input = Zeroizing::new([0u8; 64]);
    input[..32].copy_from_slice(dh_secret.as_bytes());
    input[32..].copy_from_slice(kem_secret.as_bytes());

    let hkdf: Hkdf<Sha256> = Hkdf::new(Some(root_key.as_ref()), input.as_slice());
    let mut output = Zeroizing::new([0u8; 64]);

    #[expect(
        clippy::expect_used,
        reason = "HKDF-SHA256 can expand up to 8160 bytes and we request 64"
    )]
    hkdf.expand_multi_info(
        &[V3_PROTOCOL, b"_RATCHET", transcript.digest().as_slice()],
        output.as_mut_slice(),
    )
    .expect("We should be able to expand the hybrid shared secret.");

    let mut new_root_key = Box::new([0u8; 32]);
    let mut chain_key = Box::new([0u8; 32]);
    new_root_key.copy_from_slice(&output[..32]);
    chain_key.copy_from_slice(&output[32..]);

    Some((new_root_key, chain_key))
}

impl RemoteRootKey {
    /// Start a sending chain of a version 3 session.
    pub(super) fn advance_hybrid(
        &self,
        remote_ratchet_key: &RemoteRatchetKey,
        remote_kem_key: &MlKem768PublicKey,
    ) -> Option<(RootKey, ChainKey, RatchetKey, KemRatchetKey)> {
        let ratchet_key = RatchetKey::new();
        let (kem_ciphertext, kem_secret) = remote_kem_key.encapsulate();
        let kem_key = KemRatchetKey::new(Some(kem_ciphertext.clone()));

        let public_ratchet_key = RatchetPublicKey::from(&ratchet_key);
        let transcript = RatchetTranscript {
            previous_ratchet_key: remote_ratchet_key.0.as_bytes(),
            ratchet_key: public_ratchet_key.as_ref().as_bytes(),
            previous_kem_key: remote_kem_key,
            kem_ciphertext: &kem_ciphertext,
            kem_key: kem_key.public_key(),
        };

        let (root_key, chain_key) =
            hybrid_kdf(&self.key, &ratchet_key, remote_ratchet_key, &kem_secret, &transcript)?;

        Some((RootKey::new(root_key), ChainKey::new(chain_key), ratchet_key, kem_key))
    }

    pub(super) const fn new(bytes: Box<[u8; 32]>) -> Self {
        Self { key: bytes }
    }

    pub(super) fn advance(
        &self,
        remote_ratchet_key: &RemoteRatchetKey,
    ) -> Option<(RootKey, ChainKey, RatchetKey)> {
        let ratchet_key = RatchetKey::new();
        let output = kdf(&self.key, &ratchet_key, remote_ratchet_key)?;

        let mut chain_key = Box::new([0u8; 32]);
        let mut root_key = Box::new([0u8; 32]);

        chain_key.copy_from_slice(&output[32..]);
        root_key.copy_from_slice(&output[..32]);

        let chain_key = ChainKey::new(chain_key);
        let root_key = RootKey::new(root_key);

        Some((root_key, chain_key, ratchet_key))
    }
}

impl RootKey {
    /// Start a receiving chain of a version 3 session.
    ///
    /// Returns `None` if the header has no ciphertext or if the Diffie-Hellman
    /// operation is non-contributory.
    pub(super) fn advance_hybrid(
        &self,
        old_ratchet_key: &RatchetKey,
        old_kem_key: &KemRatchetKey,
        remote_ratchet_key: &RemoteRatchetKey,
        header: &KemRatchetHeader,
    ) -> Option<(RemoteRootKey, RemoteChainKey)> {
        let kem_ciphertext = header.ciphertext.as_ref()?;
        let kem_secret = old_kem_key.decapsulate(kem_ciphertext);

        let old_public_key = RatchetPublicKey::from(old_ratchet_key);
        let transcript = RatchetTranscript {
            previous_ratchet_key: old_public_key.as_ref().as_bytes(),
            ratchet_key: remote_ratchet_key.0.as_bytes(),
            previous_kem_key: old_kem_key.public_key(),
            kem_ciphertext,
            kem_key: &header.ratchet_key,
        };

        let (root_key, chain_key) =
            hybrid_kdf(&self.key, old_ratchet_key, remote_ratchet_key, &kem_secret, &transcript)?;

        Some((RemoteRootKey::new(root_key), RemoteChainKey::new(chain_key)))
    }

    pub(super) const fn new(bytes: Box<[u8; 32]>) -> Self {
        Self { key: bytes }
    }

    pub(super) fn advance(
        &self,
        old_ratchet_key: &RatchetKey,
        remote_ratchet_key: &RemoteRatchetKey,
    ) -> Option<(RemoteRootKey, RemoteChainKey)> {
        let output = kdf(&self.key, old_ratchet_key, remote_ratchet_key)?;

        let mut chain_key = Box::new([0u8; 32]);
        let mut root_key = Box::new([0u8; 32]);

        root_key.copy_from_slice(&output[..32]);
        chain_key.copy_from_slice(&output[32..]);

        let root_key = RemoteRootKey::new(root_key);
        let chain_key = RemoteChainKey::new(chain_key);

        Some((root_key, chain_key))
    }
}

#[cfg(test)]
mod test {
    use std::collections::HashSet;

    use super::*;
    use crate::{Curve25519PublicKey, Curve25519SecretKey, types::MlKem768SecretKey};

    fn secret(byte: u8) -> Curve25519SecretKey {
        Curve25519SecretKey::from_slice(&[byte; 32])
    }

    /// Neither half alone gives the keys of a ratchet step, and nothing that
    /// goes into it is without effect.
    #[test]
    fn hybrid_step_depends_on_everything() {
        let (ours, other_ours) = (RatchetKey::from(secret(2)), RatchetKey::from(secret(3)));
        let theirs = RemoteRatchetKey::from(Curve25519PublicKey::from(&secret(4)));
        let other_theirs = RemoteRatchetKey::from(Curve25519PublicKey::from(&secret(5)));
        let kem_key = |byte| MlKem768SecretKey::from_seed([byte; 64]).public_key();
        let (previous, new, other) = (kem_key(6), kem_key(7), kem_key(8));
        let (ciphertext, kem_secret) = previous.encapsulate_with([9; 32]);
        let (other_ciphertext, other_kem_secret) = previous.encapsulate_with([10; 32]);
        let bytes = |byte: u8| [byte; 32];

        // Input number `changed` is another one, and with 0 none is.
        let step = |changed: usize| {
            let transcript = RatchetTranscript {
                previous_ratchet_key: &bytes(if changed == 5 { 0 } else { 11 }),
                ratchet_key: &bytes(if changed == 6 { 0 } else { 12 }),
                previous_kem_key: if changed == 7 { &other } else { &previous },
                kem_ciphertext: if changed == 8 { &other_ciphertext } else { &ciphertext },
                kem_key: if changed == 9 { &other } else { &new },
            };
            hybrid_kdf(
                &bytes(if changed == 1 { 0 } else { 1 }),
                if changed == 2 { &other_ours } else { &ours },
                if changed == 3 { &other_theirs } else { &theirs },
                if changed == 4 { &other_kem_secret } else { &kem_secret },
                &transcript,
            )
            .unwrap()
        };

        let steps: Vec<_> = (0..=9).map(step).collect();
        let root_keys: HashSet<_> = steps.iter().map(|(root_key, _)| root_key).collect();
        let chain_keys: HashSet<_> = steps.iter().map(|(_, chain_key)| chain_key).collect();
        assert_eq!((root_keys.len(), chain_keys.len()), (10, 10));

        // The classical step with the same keys gives something else as well.
        let classical = kdf(&bytes(1), &ours, &theirs).unwrap();
        assert_ne!(&classical[..32], steps[0].0.as_slice());
        assert_ne!(&classical[32..], steps[0].1.as_slice());
    }
}
