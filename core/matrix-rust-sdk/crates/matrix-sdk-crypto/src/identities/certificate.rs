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

//! The certificate a device carries: ML-DSA-65 signatures beside the Ed25519
//! ones that tie it to its owner's identity.
//!
//! The certificate is an entry in the `signatures` of the device's own keys, as
//! servers keep that and pass it on unchanged:
//!
//! ```text
//! signatures → <user> → "io.github.orion2809.certificate:<device>" = base64(
//!     0x02 || master ML-DSA key || self-signing ML-DSA key || identity: both signatures
//!          || device ML-DSA key || device: both signatures)
//! ```
//!
//! It holds two statements, each signed with Ed25519 and with ML-DSA. In the
//! first, the master key names itself and the self-signing key. In the second,
//! the self-signing key names the device, all the device says of itself, and
//! the first statement. The Ed25519 and Curve25519 keys are in the same answer
//! of the server and aren't repeated.
//!
//! A certificate is checked once, when the server shows it. What is stored is the
//! result, with the device ([`HybridDevice`]) and with the identity
//! ([`HybridIdentity`]).

use std::collections::{BTreeMap, BTreeSet};

use ruma::{
    DeviceId, DeviceKeyAlgorithm, DeviceKeyId, MilliSecondsSinceUnixEpoch, OwnedDeviceKeyId,
    OwnedUserId, RoomId, UserId, uint,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use vodozemac::{
    Ed25519PublicKey, Ed25519SecretKey, Ed25519Signature, LabelledMessage, MlDsa65PublicKey,
    MlDsa65SecretKey, MlDsa65Signature, MlDsaRole, base64_decode, base64_encode,
};

use crate::{
    DeviceData,
    error::SignatureError,
    olm::SignedJsonObject,
    types::{DeviceKeys, MasterPubkey, SelfSigningPubkey, Signature},
};

const ALGORITHM: &str = "io.github.orion2809.certificate";

/// The version of a device that signs its one-time keys twice, and its Olm
/// sessions with ML-DSA.
const VERSION: u8 = 2;
/// The version before, which only ties the device to its identity. It doesn't
/// count for anyone: only apps from the first hours made such certificates, and
/// a server that kept one could show the device without its later promises.
const FIRST_VERSION: u8 = 1;

/// Why a device isn't hybrid.
#[derive(Debug, Error)]
pub(crate) enum NotHybrid {
    /// The certificate doesn't say yet that the device signs its one-time keys
    /// twice. The device itself makes a new one.
    #[error("the certificate is of the first version")]
    FirstVersion,

    /// The device has no certificate.
    #[error("the device has no certificate")]
    NoCertificate,

    /// What should be the certificate has another length, version or encoding.
    #[error("the device's certificate can't be read")]
    Unreadable,

    /// The keys belong to different people.
    #[error("the keys belong to different people")]
    OtherUser,

    /// The Ed25519 signatures that connect the device with the identity
    /// aren't right. They have to be, with or without a certificate.
    #[error("the Ed25519 signatures of the device or the identity aren't right: {0}")]
    Ed25519(#[from] SignatureError),

    /// The master key didn't sign this identity.
    #[error("the certificate isn't for this identity")]
    WrongIdentity,

    /// The self-signing key didn't sign this device.
    #[error("the certificate isn't for this device")]
    WrongDevice,
}

/// Names an identity: a hash of the user ID and both master keys.
pub type Fingerprint = [u8; 32];

/// What a valid certificate adds to a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridDevice {
    /// The identity that the certificate ties the device to.
    pub fingerprint: Fingerprint,
    /// The device's own ML-DSA key.
    pub ml_dsa_key: MlDsa65PublicKey,
    /// Does the device sign its one-time keys and its sessions with that key?
    /// From then on others don't count.
    #[serde(default)]
    pub signs_keys: bool,
}

/// What the certificates of someone's devices mean for sending them something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateState {
    /// They have certificates, and at least one device that counts.
    Valid,
    /// We know them from before there were certificates, and none of their
    /// devices has one yet. The devices count all the same.
    NotYet,
    /// Their identity signed a device, but only with Ed25519. That's not enough
    /// for someone who we met since. No device counts.
    Missing,
    /// The same with someone who had certificates before.
    Gone,
    /// They have no device that their identity signed.
    NoDevice,
}

/// Is this device tied to this identity by both kinds of signatures?
///
/// This is the only place that decides it. It checks the Ed25519 signatures
/// that the device needs without a certificate, too.
pub(crate) fn check(
    device_keys: &DeviceKeys,
    master: &MasterPubkey,
    self_signing: &SelfSigningPubkey,
) -> Result<HybridDevice, NotHybrid> {
    let user = &device_keys.user_id;

    if master.user_id() != user || self_signing.user_id() != user {
        return Err(NotHybrid::OtherUser);
    }

    let certificate = Certificate::of(device_keys)?;

    device_keys.check_self_signature()?;
    self_signing.verify_device_keys(device_keys)?;
    master.verify_subkey(self_signing)?;

    let master_ed25519 = master.get_first_key().ok_or(SignatureError::MissingSigningKey)?;
    let self_signing_ed25519 =
        self_signing.get_first_key().ok_or(SignatureError::MissingSigningKey)?;

    let identity = identity_statement(
        user,
        (&master_ed25519, &certificate.master),
        (&self_signing_ed25519, &certificate.self_signing),
    );
    if !certificate.identity.is_by((&master_ed25519, &certificate.master), &identity) {
        return Err(NotHybrid::WrongIdentity);
    }

    let device =
        device_statement(certificate.version, device_keys, &identity, &certificate.device_key)?;
    if !certificate.device.is_by((&self_signing_ed25519, &certificate.self_signing), &device) {
        return Err(NotHybrid::WrongDevice);
    }

    if certificate.version != VERSION {
        return Err(NotHybrid::FirstVersion);
    }

    Ok(HybridDevice {
        fingerprint: fingerprint(user, (&master_ed25519, &certificate.master)),
        ml_dsa_key: certificate.device_key,
        signs_keys: true,
    })
}

/// The ML-DSA side of an identity, as far as we have seen it.
///
/// It works like the Ed25519 master key and its pin. The first fingerprint that
/// we see is pinned. If another one comes, someone has to accept it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HybridIdentity {
    /// What the certificates of the devices say.
    fingerprint: Option<Fingerprint>,
    /// What we have accepted.
    pinned: Option<Fingerprint>,
    /// We knew this identity before there were certificates and haven't seen
    /// one yet. Only then does a device without a certificate count.
    classical: bool,
    /// How the pinned identity was compared.
    #[serde(default)]
    checked: Checked,
    /// Did the user accept or compare the pinned identity? Otherwise it's just
    /// the first one that we saw.
    #[serde(default)]
    by_user: bool,
    /// When it was pinned.
    #[serde(default = "epoch")]
    since: MilliSecondsSinceUnixEpoch,
    /// Those that were pinned before, of which the user said that this is still
    /// the same person. The newest one is the last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<Fingerprint>,
    /// Two devices of ours saw different ones first, and the user hasn't said yet
    /// who it is. Which device was first is what their clocks say, and a clock can
    /// be set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    disputed: bool,
    /// Something of this comes from a note, and nobody else has said it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    noted: Option<Noted>,
    /// What other devices of ours said about this, and what we knew without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard: Option<Heard>,
    /// From whom we have those of `earlier` that we didn't know ourselves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier_from: Vec<(Fingerprint, Vec<Source>)>,
}

/// The ID of a device of ours, and when it said something, by the server's clock.
type Source = (String, MilliSecondsSinceUnixEpoch);

/// It can turn out later whose device one of them was. So what we know is worked
/// out anew from what we knew ourselves and what the others say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Heard {
    before: Box<HybridIdentity>,
    /// The Ed25519 key that was pinned then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master_key: Option<MasterPubkey>,
    /// The last word of each device, by its ID.
    by: BTreeMap<String, Word>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Word {
    /// When we heard it first, by the server's clock.
    at: MilliSecondsSinceUnixEpoch,
    note: Note,
    /// The devices from which that one has it, if not by itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    through: Vec<Source>,
}

/// One that was removed at the time that `out` has for it, or later than that, could
/// say what it liked.
fn is_from<'a>(
    mut sources: impl Iterator<Item = (&'a str, MilliSecondsSinceUnixEpoch)>,
    out: &BTreeMap<String, MilliSecondsSinceUnixEpoch>,
) -> bool {
    sources.any(|(who, at)| out.get(who).is_some_and(|since| at >= *since))
}

/// So many devices of a user are listened to.
const MOST_HEARD: usize = 50;

/// Every device that was ever approved can write notes, also after it was
/// removed. So we keep what we knew without them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Noted {
    /// When the last one of them was taken in here.
    at: MilliSecondsSinceUnixEpoch,
    before: Box<HybridIdentity>,
    /// The Ed25519 key that was pinned then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master_key: Option<MasterPubkey>,
}

fn epoch() -> MilliSecondsSinceUnixEpoch {
    MilliSecondsSinceUnixEpoch(uint!(0))
}

/// How two people compared their identities, if they did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Checked {
    /// They didn't.
    #[default]
    No,
    /// Before there were certificates. The Ed25519 key that they compared then
    /// signed the ML-DSA key.
    Before,
    /// With the keys of both kinds.
    Yes,
}

/// How many identities of one person from before are kept.
const MOST_EARLIER: usize = 3;

/// As whom another device of ours knows somebody.
#[derive(Clone, Debug)]
pub(crate) struct Told {
    pub(crate) fingerprint: Fingerprint,
    pub(crate) by_user: bool,
    pub(crate) since: MilliSecondsSinceUnixEpoch,
    /// The user compared it there, with the keys of both kinds.
    pub(crate) checked: bool,
    /// See [`HybridIdentity::earlier`].
    pub(crate) earlier: Vec<Fingerprint>,
    /// The ID of the device that says it, and those from which it has that.
    pub(crate) who: String,
    pub(crate) through: Vec<Source>,
    /// When we heard it first, by the server's clock.
    pub(crate) at: MilliSecondsSinceUnixEpoch,
}

/// What one of our devices tells the others about the identity of someone. It's
/// sealed, see [`OlmMachine::exchange_checked_note`].
///
/// [`OlmMachine::exchange_checked_note`]: crate::OlmMachine::exchange_checked_note
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    pub(crate) user: OwnedUserId,
    fingerprint: Fingerprint,
    checked: Checked,
    by_user: bool,
    since: MilliSecondsSinceUnixEpoch,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<Fingerprint>,
}

impl Note {
    pub(crate) fn says_the_same(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint
            && self.checked == other.checked
            && self.by_user == other.by_user
    }
}

impl HybridIdentity {
    /// An identity that we meet now.
    pub(crate) fn new() -> Self {
        Self { classical: !required(), ..Self::known_before() }
    }

    /// An identity that was stored before there were certificates.
    pub(crate) fn known_before() -> Self {
        Self {
            fingerprint: None,
            pinned: None,
            classical: true,
            checked: Checked::No,
            by_user: false,
            since: epoch(),
            earlier: Vec::new(),
            disputed: false,
            noted: None,
            heard: None,
            earlier_from: Vec::new(),
        }
    }

    /// Our own identity, whose private keys we have.
    pub(crate) fn ours(fingerprint: Fingerprint) -> Self {
        Self {
            fingerprint: Some(fingerprint),
            pinned: Some(fingerprint),
            classical: false,
            ..Self::known_before()
        }
    }

    /// Does a new device count, although it has no certificate?
    pub(crate) fn is_classical(&self) -> bool {
        self.classical
    }

    /// Did we, or another device of ours, ever see a valid certificate?
    pub(crate) fn had_certificate(&self) -> bool {
        self.fingerprint.is_some() || self.pinned.is_some()
    }

    /// The fingerprint that the devices show now.
    pub(crate) fn fingerprint(&self) -> Option<&Fingerprint> {
        self.fingerprint.as_ref()
    }

    /// Does the identity vouch for the device? The Ed25519 signatures have to
    /// be checked as well.
    ///
    /// A device that was there before the first certificate still counts. Its
    /// other keys can't change any more.
    pub(crate) fn vouches_for(&self, device: &DeviceData) -> bool {
        match device.hybrid() {
            Some(hybrid) => self.fingerprint == Some(hybrid.fingerprint),
            None => device.is_known_before(),
        }
    }

    /// Have the identity's keys changed since we accepted them?
    pub(crate) fn has_pin_violation(&self) -> bool {
        self.pinned.is_some() && (self.disputed || self.pinned != self.fingerprint)
    }

    /// The Ed25519 master key is another one, so what we saw of the last one's
    /// devices is no longer true.
    pub(crate) fn master_key_changed(&mut self) {
        self.fingerprint = None;
    }

    /// Was the pinned identity compared, whatever the devices show now?
    pub(crate) fn was_compared(&self) -> bool {
        self.checked > Checked::No
    }

    pub(crate) fn has_same_pin(&self, other: &Self) -> bool {
        self.pinned == other.pinned
    }

    /// Take in what the certificates of all the user's devices say.
    pub(crate) fn see(&mut self, fingerprints: &BTreeSet<Fingerprint>) {
        let known = [self.fingerprint, self.pinned].into_iter().flatten();
        let shown = known.into_iter().find(|known| fingerprints.contains(known)).or_else(|| {
            // Two new ones at once tell nothing, so neither is taken.
            fingerprints.first().copied().filter(|_| fingerprints.len() == 1)
        });

        if shown.is_some() {
            self.fingerprint = shown;
        }
    }

    /// The user accepts what the devices show now. From the first certificate on
    /// nothing less will do.
    pub(crate) fn pin(&mut self) {
        self.pin_as(true);
    }

    /// The same, and the user says that it's still the person from before.
    pub(crate) fn pin_as_the_same(&mut self) {
        // Also if we know the one from before only from another device.
        let earlier = self.pinned.filter(|_| self.by_user && !self.disputed).zip(self.heard_from());
        if self.decide(|known| {
            known.pin_as_the_same();
            if let Some((earlier, from)) = earlier
                && known.pinned != Some(earlier)
                && !known.earlier.contains(&earlier)
            {
                known.earlier.push(earlier);
                let too_many = known.earlier.len().saturating_sub(MOST_EARLIER);
                known.earlier.drain(..too_many);
                known.earlier_from.push((earlier, from));
                known.earlier_from.retain(|(one, _)| known.earlier.contains(one));
            }
        }) {
            return;
        }
        let mut earlier = std::mem::take(&mut self.earlier);
        // If two devices first saw somebody else each, nobody knows whether this one was ever
        // them.
        earlier.extend(self.pinned.filter(|_| !self.disputed));
        earlier.retain(|one| Some(*one) != self.fingerprint);
        let too_many = earlier.len().saturating_sub(MOST_EARLIER);
        earlier.drain(..too_many);
        self.pin_as(true);
        self.earlier = earlier;
    }

    /// Accept the first certificate without asking. If they compared pictures
    /// before, that goes on to count: the key that they compared has signed the
    /// certificate.
    pub(crate) fn pin_first(&mut self, was_checked: bool) {
        if self.pinned.is_none() && self.fingerprint.is_some() {
            if self.decide(|known| known.pin_first(was_checked)) {
                return;
            }
            self.pin_as(was_checked);
            if was_checked {
                self.checked = Checked::Before;
            }
        }
    }

    /// What the user says here stays when it turns out whose device one of the
    /// others was, and nothing of what that one said may come in with it.
    fn decide(&mut self, decision: impl FnOnce(&mut Self)) -> bool {
        let Some(heard) = &mut self.heard else { return false };
        let known = &mut heard.before;
        known.fingerprint = self.fingerprint;
        known.classical &= self.classical;
        known.since = known.since.max(self.since);
        decision(known);
        // It's the one that is shown now.
        heard.master_key = None;
        self.work_out();

        true
    }

    fn pin_as(&mut self, by_user: bool) {
        if self.decide(|known| known.pin_as(by_user)) {
            return;
        }
        self.classical &= self.pinned.is_none() && self.fingerprint.is_none();
        if self.pinned != self.fingerprint {
            self.checked = Checked::No;
            // Whoever compares pictures says who this is, and not who the one before was.
            self.earlier.clear();
            self.earlier_from.clear();
        }
        self.pinned = self.fingerprint;
        self.noted = None;
        self.disputed = false;
        self.by_user = by_user;
        // Later than anything that was decided before, even if a clock is wrong.
        let before = if is_never(self.since, A_DAY) { uint!(0) } else { self.since.0 };
        self.since = MilliSecondsSinceUnixEpoch::now()
            .max(MilliSecondsSinceUnixEpoch(before.saturating_add(uint!(1))));
    }

    /// The user compared the identity that the devices show now.
    pub(crate) fn check(&mut self) {
        if self.decide(Self::check) {
            return;
        }
        self.pin();
        if self.pinned.is_some() {
            self.checked = Checked::Yes;
        }
    }

    /// Did the user compare the identity that the devices show now? An Ed25519
    /// signature that says so has to be there as well.
    ///
    /// Before the first certificate that signature is all there is.
    pub(crate) fn is_checked(&self) -> bool {
        match self.fingerprint {
            Some(_) => self.checked > Checked::No && self.pinned == self.fingerprint,
            None => self.classical,
        }
    }

    /// Was it compared before there were certificates, and not since?
    pub(crate) fn was_checked_before(&self) -> bool {
        self.is_checked() && self.checked == Checked::Before
    }

    /// What our other devices should know.
    pub(crate) fn note(&self, user: &UserId) -> Option<Note> {
        Some(Note {
            user: user.to_owned(),
            fingerprint: self.pinned?,
            checked: self.checked,
            by_user: self.by_user,
            since: self.since,
            earlier: self.earlier.clone(),
        })
    }

    /// A device of ours says as whom it knows them, and nothing else. It counts
    /// as in [`Self::take_in`]: a device that has just come, and to which the
    /// server showed somebody else, doesn't change what an older one knows.
    ///
    /// Unlike with a note, we know which device says it, and that it wasn't
    /// removed. So it stays when a note doesn't count any more, until that device
    /// is removed, see [`Self::doubt_told`].
    pub(crate) fn told(&mut self, user: &UserId, by: Told) -> bool {
        let before = self.clone();
        let note = Note {
            user: user.to_owned(),
            fingerprint: by.fingerprint,
            // To compare somebody is a decision.
            checked: if by.checked && by.by_user { Checked::Yes } else { Checked::No },
            by_user: by.by_user,
            since: by.since,
            earlier: by.earlier,
        };

        let mut known = self.clone();
        known.weigh_told(&note);
        // One that changes nothing now can count once a later one comes.
        if self.heard.is_none() && known == before && before.pinned == Some(note.fingerprint) {
            return false;
        }
        let heard = self.heard.get_or_insert_with(|| Heard {
            before: Box::new(before.clone()),
            master_key: None,
            by: BTreeMap::new(),
        });
        let known = heard.by.get(&by.who);
        if known.is_none_or(|word| word.note != note || word.through != by.through)
            && (known.is_some() || heard.by.len() < MOST_HEARD)
        {
            heard.by.insert(by.who, Word { at: by.at, note, through: by.through });
        }
        self.work_out();

        *self != before
    }

    fn weigh_told(&mut self, note: &Note) {
        self.weigh(note, A_DAY);
        if let Some(noted) = &mut self.noted {
            noted.before.weigh(note, A_DAY);
            let known = &noted.before;
            if (known.pinned, known.checked, known.by_user)
                == (self.pinned, self.checked, self.by_user)
            {
                // What a note said besides goes with it.
                self.earlier = known.earlier.clone();
                self.disputed = known.disputed;
                self.noted = None;
            }
        }
    }

    /// From what we knew ourselves and the words of the others.
    fn work_out(&mut self) {
        let Some(heard) = self.heard.take() else { return };
        let mut known = (*heard.before).clone();
        known.fingerprint = self.fingerprint;
        known.classical &= self.classical;
        // In the order in which they came.
        let mut words: Vec<_> = heard.by.values().collect();
        words.sort_by_key(|word| word.at);
        let before = (known.pinned, known.checked, known.disputed);
        let earlier = (known.earlier.clone(), known.earlier_from.clone());
        for word in &words {
            known.weigh_told(&word.note);
        }
        // The server chooses in which order they come, so what else they say of the one that counts doesn't depend on
        // it. And the user is asked if they give way to somebody else, or if the first ones of a new device differ.
        let counts = |word: &&&Word| !word.note.by_user || !is_never(word.note.since, A_DAY);
        let of_it = words.iter().filter(counts).map(|word| &word.note);
        let of_it = of_it.filter(|note| Some(note.fingerprint) == known.pinned);
        let checked = of_it.map(|note| note.checked).max().unwrap_or_default();
        known.checked = known.checked.max(checked);
        if before.0.is_some() && before.0 == known.pinned {
            known.checked = known.checked.max(before.1);
            (known.earlier, known.earlier_from) = earlier;
        } else {
            let of_it = words.iter().filter(counts).map(|word| &word.note);
            let of_it = of_it.filter(|note| Some(note.fingerprint) == known.pinned);
            // Whoever went on with them first knew best who they were before.
            let first = |note: &&Note| {
                (note.by_user, std::cmp::Reverse(note.since), note.earlier.clone())
            };
            let said = of_it.max_by_key(first);
            if let Some(note) = said {
                let earlier = note.earlier.iter().rev().take(MOST_EARLIER).rev();
                known.earlier = earlier.copied().collect();
            }
        }
        if known.by_user {
            known.disputed = false;
        } else if before.0.is_none() {
            let mut all = words.iter().filter(counts).map(|word| word.note.fingerprint);
            known.disputed = before.2 || all.any(|one| Some(one) != known.pinned);
        } else {
            // Not if they gave way only until the next word came.
            known.disputed = before.2 || before.0 != known.pinned;
        }
        known.heard = Some(heard).filter(|heard| !heard.by.is_empty());
        *self = known;
    }

    /// These devices were removed, each at its time, and what they have said since
    /// then doesn't count, nor what others have from them. What they said until
    /// then does. Returns the master key that was pinned before any of them, if
    /// that changed anything.
    pub(crate) fn doubt_told(
        &mut self,
        out: &BTreeMap<String, MilliSecondsSinceUnixEpoch>,
    ) -> Option<Option<MasterPubkey>> {
        let before = self.clone();
        self.forget_earlier(out);
        let Some(heard) = self.heard.as_mut() else {
            return (*self != before).then_some(None);
        };
        heard.before.forget_earlier(out);
        heard.by.retain(|who, word| {
            let through = word.through.iter().map(|(who, at)| (&**who, *at));
            !is_from(std::iter::once((&**who, word.at)).chain(through), out)
        });
        let master_key = heard.master_key.clone();
        self.work_out();

        (*self != before).then_some(master_key)
    }

    fn forget_earlier(&mut self, out: &BTreeMap<String, MilliSecondsSinceUnixEpoch>) {
        self.earlier_from.retain(|(one, from)| {
            let stays = !is_from(from.iter().map(|(who, at)| (&**who, *at)), out);
            if !stays {
                self.earlier.retain(|earlier| earlier != one);
            }
            stays
        });
    }

    /// The devices from which we have that, unless we know it ourselves, and when
    /// each of them said it. Nothing
    /// if there are more than another one would take: it has to know them all.
    pub(crate) fn heard_from(&self) -> Option<Vec<Source>> {
        let Some(heard) = &self.heard else { return Some(Vec::new()) };
        // A note can be from any of them.
        let before = heard.before.noted.as_ref().map_or(&heard.before, |noted| &noted.before);
        if (before.pinned, before.checked, before.by_user, before.since)
            == (self.pinned, self.checked, self.by_user, self.since)
        {
            return Some(Vec::new());
        }
        let from = heard.by.iter().filter(|(_, word)| Some(word.note.fingerprint) == self.pinned);
        let mut all: BTreeMap<&String, MilliSecondsSinceUnixEpoch> = BTreeMap::new();
        for (who, word) in from {
            let through = word.through.iter().map(|(who, at)| (who, *at));
            for (who, at) in std::iter::once((who, word.at)).chain(through) {
                let last = all.entry(who).or_insert(at);
                *last = at.max(*last);
            }
        }
        (all.len() <= MOST_HEARD)
            .then(|| all.into_iter().map(|(who, at)| (who.clone(), at)).collect())
    }

    /// Who they are for us, whomever the server shows.
    pub(crate) fn known_as(&self) -> Option<Fingerprint> {
        self.pinned
    }

    /// Since when somebody is known by this fingerprint, and whether the user
    /// decided it. Nothing if we have that from a note alone: our word counts
    /// more than one.
    pub(crate) fn known_since(&self) -> Option<Told> {
        let known = self.noted.as_ref().map_or(self, |noted| &noted.before);
        let fingerprint = known.pinned.filter(|_| known.pinned == self.pinned)?;

        Some(Told {
            fingerprint,
            by_user: known.by_user,
            since: known.since,
            checked: known.checked == Checked::Yes,
            earlier: known.earlier.clone(),
            who: String::new(),
            through: self.heard_from()?,
            at: MilliSecondsSinceUnixEpoch::now(),
        })
    }

    /// Those that were pinned before, of which the user said that it's still the
    /// same person. Also if only a note says so.
    pub(crate) fn earlier(&self) -> &[Fingerprint] {
        &self.earlier
    }

    /// Take in what the note of another device of ours says. Returns `true` if
    /// that changed anything. See [`Self::weigh`].
    pub(crate) fn take_in(&mut self, note: &Note) -> bool {
        if let Some(heard) = &mut self.heard {
            let changed = heard.before.take_in(note);
            self.work_out();
            return changed;
        }
        let mut before = self.clone();
        if !self.weigh(note, 0) {
            return false;
        }
        let (before, master_key) = match before.noted.take() {
            Some(noted) => (noted.before, noted.master_key),
            None => (Box::new(before), None),
        };
        self.noted = Some(Noted { at: MilliSecondsSinceUnixEpoch::now(), before, master_key });

        true
    }

    /// This master key was pinned before a note said anything.
    pub(crate) fn keep_master_key(&mut self, pinned: &MasterPubkey) {
        if let Some(noted) = &mut self.noted {
            noted.master_key.get_or_insert_with(|| pinned.clone());
        }
        if let Some(heard) = &mut self.heard {
            heard.master_key.get_or_insert_with(|| pinned.clone());
            heard.before.keep_master_key(pinned);
        }
    }

    /// A device was removed at this time, so what notes have said since then
    /// doesn't count. Returns the master key that was pinned before them, if
    /// that changed anything.
    pub(crate) fn doubt_notes(
        &mut self,
        since: MilliSecondsSinceUnixEpoch,
    ) -> Option<Option<MasterPubkey>> {
        if let Some(heard) = &mut self.heard {
            let master_key = heard.before.doubt_notes(since)?;
            heard.master_key.clone_from(&master_key);
            self.work_out();
            return Some(master_key);
        }
        let noted = self.noted.take_if(|noted| noted.at >= since)?;
        *self = Self { fingerprint: self.fingerprint, ..*noted.before };

        Some(noted.master_key)
    }

    /// Would this note change what the other one says?
    pub(crate) fn is_news_for(note: &Note, other: &Note) -> bool {
        let mut known = Self::new();
        known.weigh(other, A_DAY);
        known.weigh(note, A_DAY)
    }

    /// Weigh what we know against what another device of ours knows, and keep
    /// what counts more. Returns `true` if that changed anything.
    ///
    /// What the user decided counts more than what a device just saw first. Of
    /// two decisions the later one counts, and of two first looks the earlier
    /// one. A device that has seen no certificate yet waits for its own first
    /// look, as it may have to carry over a comparison.
    ///
    /// Which of two first looks was earlier is what the clocks of the devices say. A
    /// new one whose clock is behind would make whomever the server shows it the
    /// true one everywhere. So whoever gives way to an earlier look asks the user,
    /// whoever is shown.
    fn weigh(&mut self, note: &Note, more: u64) -> bool {
        let before = self.clone();
        // Also if it's from days to come: two devices whose clocks differ would never agree
        // otherwise, and whoever decides after that is later still, see `pin_as`. But there is
        // nothing later than the end of all times.
        let since = note.since;
        if note.by_user && is_never(since, more) {
            return false;
        }
        // An app from before took that in. It was nobody's decision.
        let by_user = self.by_user && !is_never(self.since, A_DAY);

        if self.pinned == Some(note.fingerprint) {
            self.checked = self.checked.max(note.checked);
            self.since = match (note.by_user, by_user) {
                (true, true) => since.max(self.since),
                (true, false) => since,
                (false, true) => self.since,
                // Of two first looks the earlier one counts.
                (false, false) => since.min(self.since),
            };
            self.by_user |= note.by_user;
            self.disputed &= !note.by_user;
        } else if match (note.by_user, by_user && self.pinned.is_some()) {
            // The fingerprints are there so that two devices always agree.
            (true, true) => (since, Some(note.fingerprint)) > (self.since, self.pinned),
            (false, false) => match self.pinned {
                Some(pinned) => (since, note.fingerprint) < (self.since, pinned),
                None => !self.classical,
            },
            (note, _) => note,
        } {
            self.disputed = !note.by_user && self.pinned.is_some();
            self.pinned = Some(note.fingerprint);
            self.classical = false;
            self.checked = note.checked;
            self.by_user = note.by_user;
            self.since = since;
            // The one that this device knew until now is only among them if the other one says so:
            // the server can have shown it somebody else. And a device that knew the right one all
            // along doesn't take in whom another one had taken for them.
            let earlier = note.earlier.iter().rev().take(MOST_EARLIER).rev();
            self.earlier = earlier.copied().collect();
            self.earlier_from.clear();
        }

        *self != before
    }
}

/// Whether nobody can have decided anything at that time. The limit moves with
/// the clock, so whoever decides a moment after somebody who named the latest
/// possible time can still be later. What the user's devices say themselves may
/// be `more` than that, so that it corrects whatever a note says.
fn is_never(time: MilliSecondsSinceUnixEpoch, more: u64) -> bool {
    u64::from(time.0) > u64::from(MilliSecondsSinceUnixEpoch::now().0) + TOO_FAR + more
}

const A_DAY: u64 = 24 * 60 * 60 * 1000;

/// In milliseconds. No clock is ahead by a hundred years.
const TOO_FAR: u64 = 3_155_760_000_000;

impl Default for HybridIdentity {
    /// For what was stored without this field.
    fn default() -> Self {
        Self::known_before()
    }
}

/// Do people and devices that we meet now need a certificate?
///
/// Only tests can say no, as most of them use keys that were made long before
/// there were certificates.
pub(crate) fn required() -> bool {
    #[cfg(any(test, feature = "testing"))]
    return testing::REQUIRED.get();

    #[cfg(not(any(test, feature = "testing")))]
    true
}

#[cfg(any(test, feature = "testing"))]
pub(crate) mod testing {
    use std::cell::Cell;

    thread_local! {
        pub(super) static REQUIRED: Cell<bool> = const { Cell::new(false) };
    }

    /// From now on this test's thread works like the app.
    #[cfg(test)]
    pub(crate) fn require_certificates() {
        REQUIRED.set(true);
    }
}

/// Give the device a certificate, in place of one it may have.
///
/// Whoever calls this has made sure that the keys are the device's own, and that
/// it signs its one-time keys twice.
pub(crate) fn certify(
    device_keys: &mut DeviceKeys,
    device_key: &MlDsa65SecretKey,
    master: &HybridSigner<'_>,
    self_signing: &HybridSigner<'_>,
) -> Result<(), SignatureError> {
    certify_as(VERSION, device_keys, device_key, master, self_signing)
}

/// A certificate as the first apps made it.
#[cfg(test)]
pub(crate) fn certify_first_version(
    device_keys: &mut DeviceKeys,
    device_key: &MlDsa65SecretKey,
    master: &HybridSigner<'_>,
    self_signing: &HybridSigner<'_>,
) -> Result<(), SignatureError> {
    certify_as(FIRST_VERSION, device_keys, device_key, master, self_signing)
}

fn certify_as(
    version: u8,
    device_keys: &mut DeviceKeys,
    device_key: &MlDsa65SecretKey,
    master: &HybridSigner<'_>,
    self_signing: &HybridSigner<'_>,
) -> Result<(), SignatureError> {
    let identity = identity_statement(
        &device_keys.user_id,
        (&master.ed25519.public_key(), master.ml_dsa.public_key()),
        (&self_signing.ed25519.public_key(), self_signing.ml_dsa.public_key()),
    );
    let device = device_statement(version, device_keys, &identity, device_key.public_key())?;

    let certificate = Certificate {
        version,
        master: master.ml_dsa.public_key().clone(),
        self_signing: self_signing.ml_dsa.public_key().clone(),
        identity: master.sign(&identity)?,
        device_key: device_key.public_key().clone(),
        device: self_signing.sign(&device)?,
    };

    device_keys.signatures.add_signature(
        device_keys.user_id.clone(),
        entry(&device_keys.device_id),
        Signature::Other(certificate.to_base64()),
    );

    Ok(())
}

/// What someone says about a room, signed by their identity with both kinds of
/// signatures. It names the identity in the same way as a certificate does, so
/// that whoever has seen one can check it.
///
/// ```text
/// base64(0x01 || master ML-DSA key || self-signing ML-DSA key || identity: both signatures
///             || words: both signatures)
/// ```
pub(crate) fn sign_words(
    user: &UserId,
    room: &RoomId,
    words: &str,
    master: &HybridSigner<'_>,
    self_signing: &HybridSigner<'_>,
) -> Result<String, SignatureError> {
    let identity = identity_statement(
        user,
        (&master.ed25519.public_key(), master.ml_dsa.public_key()),
        (&self_signing.ed25519.public_key(), self_signing.ml_dsa.public_key()),
    );
    let signed = SignedWords {
        master: master.ml_dsa.public_key().clone(),
        self_signing: self_signing.ml_dsa.public_key().clone(),
        identity: master.sign(&identity)?,
        words: self_signing.sign(&words_statement(user, &identity, room, words))?,
    };

    Ok(base64_encode(signed.to_bytes()))
}

/// The identity that signed these words, if both kinds of signatures are right.
/// Whoever asks has to compare it with the one that they know.
pub(crate) fn who_signed(
    room: &RoomId,
    words: &str,
    signature: &str,
    master: &MasterPubkey,
    self_signing: &SelfSigningPubkey,
) -> Option<Fingerprint> {
    let user = master.user_id();
    if self_signing.user_id() != user {
        return None;
    }
    let signed = SignedWords::from_bytes(&base64_decode(signature).ok()?)?;

    master.verify_subkey(self_signing).ok()?;
    let master = (&master.get_first_key()?, &signed.master);
    let self_signing = (&self_signing.get_first_key()?, &signed.self_signing);
    let identity = identity_statement(user, master, self_signing);
    let statement = words_statement(user, &identity, room, words);

    (signed.identity.is_by(master, &identity) && signed.words.is_by(self_signing, &statement))
        .then(|| fingerprint(user, master))
}

fn words_statement(
    user: &UserId,
    identity: &LabelledMessage,
    room: &RoomId,
    words: &str,
) -> LabelledMessage {
    LabelledMessage::new(
        "words about a room",
        &[user.as_bytes(), &identity.digest(), room.as_bytes(), words.as_bytes()],
    )
}

struct SignedWords {
    master: MlDsa65PublicKey,
    self_signing: MlDsa65PublicKey,
    identity: HybridSignature,
    words: HybridSignature,
}

impl SignedWords {
    const VERSION: u8 = 0x01;
    const LENGTH: usize = 1 + 2 * MlDsa65PublicKey::LENGTH + 2 * HybridSignature::LENGTH;

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::LENGTH || bytes.first() != Some(&Self::VERSION) {
            return None;
        }
        let mut parts = Parts(&bytes[1..]);

        Some(Self {
            master: parts.key()?,
            self_signing: parts.key()?,
            identity: parts.signature()?,
            words: parts.signature()?,
        })
    }

    fn to_bytes(&self) -> Vec<u8> {
        [
            &[Self::VERSION][..],
            self.master.as_bytes(),
            self.self_signing.as_bytes(),
            &self.identity.ed25519.to_bytes(),
            self.identity.ml_dsa.as_bytes(),
            &self.words.ed25519.to_bytes(),
            self.words.ml_dsa.as_bytes(),
        ]
        .concat()
    }
}

/// Take the certificate out, for places where the device's keys only name it.
pub(crate) fn remove(device_keys: &mut DeviceKeys) {
    device_keys.signatures.remove(&device_keys.user_id, &entry(&device_keys.device_id));
}

/// The name the certificate has among the device's signatures.
fn entry(device_id: &DeviceId) -> OwnedDeviceKeyId {
    DeviceKeyId::from_parts(DeviceKeyAlgorithm::from(ALGORITHM), device_id)
}

type HybridKey<'a> = (&'a Ed25519PublicKey, &'a MlDsa65PublicKey);

fn identity_statement(
    user: &UserId,
    master: HybridKey<'_>,
    self_signing: HybridKey<'_>,
) -> LabelledMessage {
    LabelledMessage::new(
        "identity",
        &[
            user.as_bytes(),
            master.0.as_bytes(),
            master.1.as_bytes(),
            self_signing.0.as_bytes(),
            self_signing.1.as_bytes(),
        ],
    )
}

fn device_statement(
    version: u8,
    device_keys: &DeviceKeys,
    identity: &LabelledMessage,
    ml_dsa_key: &MlDsa65PublicKey,
) -> Result<LabelledMessage, SignatureError> {
    let ed25519 = device_keys.ed25519_key().ok_or(SignatureError::MissingSigningKey)?;
    let curve25519 = device_keys.curve25519_key().ok_or(SignatureError::MissingSigningKey)?;

    Ok(LabelledMessage::new(
        if version == FIRST_VERSION { "device" } else { "device that signs its keys" },
        &[
            device_keys.user_id.as_bytes(),
            device_keys.device_id.as_bytes(),
            &identity.digest(),
            ed25519.as_bytes(),
            curve25519.as_bytes(),
            ml_dsa_key.as_bytes(),
            // All the device says of itself: what it signs with Ed25519.
            &Sha256::digest(device_keys.to_canonical_json()?),
        ],
    ))
}

fn fingerprint(user: &UserId, master: HybridKey<'_>) -> Fingerprint {
    LabelledMessage::new(
        "fingerprint",
        &[user.as_bytes(), master.0.as_bytes(), master.1.as_bytes()],
    )
    .digest()
}

/// An Ed25519 key together with its ML-DSA key.
pub(crate) struct HybridSigner<'a> {
    ed25519: &'a Ed25519SecretKey,
    ml_dsa: MlDsa65SecretKey,
}

impl<'a> HybridSigner<'a> {
    pub(crate) fn new(ed25519: &'a Ed25519SecretKey, role: MlDsaRole) -> Self {
        Self { ed25519, ml_dsa: ed25519.ml_dsa_65(role) }
    }

    /// An Ed25519 key with an ML-DSA key that isn't its own.
    #[cfg(test)]
    pub(crate) fn with_other_key(ed25519: &'a Ed25519SecretKey, other: &Ed25519SecretKey) -> Self {
        Self { ed25519, ml_dsa: other.ml_dsa_65(MlDsaRole::Master) }
    }

    /// The fingerprint of an identity with this master key.
    pub(crate) fn fingerprint(&self, user: &UserId) -> Fingerprint {
        fingerprint(user, (&self.ed25519.public_key(), self.ml_dsa.public_key()))
    }

    fn sign(&self, message: &LabelledMessage) -> Result<HybridSignature, SignatureError> {
        Ok(HybridSignature {
            ed25519: self.ed25519.sign(message.as_bytes()),
            ml_dsa: self.ml_dsa.sign(message)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HybridSignature {
    ed25519: Ed25519Signature,
    ml_dsa: MlDsa65Signature,
}

impl HybridSignature {
    const LENGTH: usize = Ed25519Signature::LENGTH + MlDsa65Signature::LENGTH;

    /// Both halves have to be right.
    fn is_by(&self, key: HybridKey<'_>, message: &LabelledMessage) -> bool {
        key.0.verify(message.as_bytes(), &self.ed25519).is_ok()
            && key.1.verify(message, &self.ml_dsa).is_ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Certificate {
    version: u8,
    master: MlDsa65PublicKey,
    self_signing: MlDsa65PublicKey,
    identity: HybridSignature,
    device_key: MlDsa65PublicKey,
    device: HybridSignature,
}

impl Certificate {
    const LENGTH: usize = 1 + 3 * MlDsa65PublicKey::LENGTH + 2 * HybridSignature::LENGTH;

    /// Read the certificate of a device, without checking it.
    fn of(device_keys: &DeviceKeys) -> Result<Self, NotHybrid> {
        let signature = device_keys
            .signatures
            .get(&device_keys.user_id)
            .and_then(|signatures| signatures.get(&entry(&device_keys.device_id)))
            .ok_or(NotHybrid::NoCertificate)?;

        match signature {
            Ok(Signature::Other(text)) => base64_decode(text)
                .ok()
                .and_then(|bytes| Self::from_bytes(&bytes))
                .ok_or(NotHybrid::Unreadable),
            _ => Err(NotHybrid::Unreadable),
        }
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::LENGTH {
            return None;
        }

        let mut parts = Parts(bytes);
        let version = *parts.next(1)?.first()?;
        if ![FIRST_VERSION, VERSION].contains(&version) {
            return None;
        }

        Some(Self {
            version,
            master: parts.key()?,
            self_signing: parts.key()?,
            identity: parts.signature()?,
            device_key: parts.key()?,
            device: parts.signature()?,
        })
    }

    fn to_base64(&self) -> String {
        base64_encode(self.to_bytes())
    }

    fn to_bytes(&self) -> Vec<u8> {
        [
            &[self.version][..],
            self.master.as_bytes(),
            self.self_signing.as_bytes(),
            &self.identity.ed25519.to_bytes(),
            self.identity.ml_dsa.as_bytes(),
            self.device_key.as_bytes(),
            &self.device.ed25519.to_bytes(),
            self.device.ml_dsa.as_bytes(),
        ]
        .concat()
    }
}

/// The rest of the bytes that are being read.
struct Parts<'a>(&'a [u8]);

impl<'a> Parts<'a> {
    fn next(&mut self, length: usize) -> Option<&'a [u8]> {
        let (part, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(part)
    }

    fn key(&mut self) -> Option<MlDsa65PublicKey> {
        MlDsa65PublicKey::from_slice(self.next(MlDsa65PublicKey::LENGTH)?).ok()
    }

    fn signature(&mut self) -> Option<HybridSignature> {
        Some(HybridSignature {
            ed25519: Ed25519Signature::from_slice(self.next(Ed25519Signature::LENGTH)?).ok()?,
            ml_dsa: MlDsa65Signature::from_slice(self.next(MlDsa65Signature::LENGTH)?).ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use assert_matches::assert_matches;
    use matrix_sdk_test::async_test;
    use proptest::prelude::*;
    use ruma::{UInt, canonical_json::to_canonical_value, device_id, serde::Raw, user_id};
    use serde_json::{Value, json};
    use vodozemac::Curve25519PublicKey;

    use super::*;
    use crate::{
        Account,
        olm::PrivateCrossSigningIdentity,
        types::{DeviceKey, OneTimeKey, one_time_key_algorithm},
    };

    /// Someone with an identity and a device.
    struct Person {
        account: Account,
        identity: PrivateCrossSigningIdentity,
        master: MasterPubkey,
        self_signing: SelfSigningPubkey,
        /// The device as others see it.
        device_keys: DeviceKeys,
    }

    impl Person {
        async fn new(user: &UserId, device: &DeviceId) -> Self {
            Self::with_identity(PrivateCrossSigningIdentity::new(user.to_owned()), device).await
        }

        async fn with_identity(identity: PrivateCrossSigningIdentity, device: &DeviceId) -> Self {
            let account = Account::with_device_id(identity.user_id(), device);
            let public = identity.to_public_identity().await.unwrap();
            let mut device_keys = account.device_keys();
            identity.sign_device_keys(&mut device_keys).await.unwrap();
            identity
                .certify_device(&mut device_keys, &account.ml_dsa_65_key().unwrap())
                .await
                .unwrap();

            Self {
                account,
                identity,
                master: public.master_key().clone(),
                self_signing: public.self_signing_key().clone(),
                device_keys,
            }
        }

        async fn alice() -> Self {
            Self::new(user_id!("@alice:example.org"), device_id!("ALICE")).await
        }

        fn check(&self, device_keys: &DeviceKeys) -> Result<HybridDevice, NotHybrid> {
            check(device_keys, &self.master, &self.self_signing)
        }

        fn certificate(&self) -> Certificate {
            Certificate::of(&self.device_keys).unwrap()
        }

        /// The device with this in place of its certificate.
        fn with(&self, certificate: &str) -> DeviceKeys {
            put(self.device_keys.clone(), certificate)
        }

        /// The device with something else in it, and with both Ed25519
        /// signatures made anew.
        async fn signed_again(&self, change: impl FnOnce(&mut DeviceKeys)) -> DeviceKeys {
            let mut device_keys = self.device_keys.clone();
            change(&mut device_keys);
            let signature =
                self.account.sign_json(to_canonical_value(&device_keys).unwrap()).unwrap();
            device_keys.signatures.add_signature(
                device_keys.user_id.clone(),
                DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, &device_keys.device_id),
                signature,
            );
            self.identity.sign_device_keys(&mut device_keys).await.unwrap();
            check_ed25519(&device_keys, self);

            device_keys
        }
    }

    fn put(mut device_keys: DeviceKeys, certificate: &str) -> DeviceKeys {
        device_keys.signatures.add_signature(
            device_keys.user_id.clone(),
            entry(&device_keys.device_id),
            Signature::Other(certificate.to_owned()),
        );
        device_keys
    }

    /// What counts today is right.
    fn check_ed25519(device_keys: &DeviceKeys, person: &Person) {
        device_keys.check_self_signature().unwrap();
        person.self_signing.verify_device_keys(device_keys).unwrap();
        person.master.verify_subkey(&person.self_signing).unwrap();
    }

    fn other_curve25519(device_keys: &mut DeviceKeys) {
        let id = DeviceKeyId::from_parts(DeviceKeyAlgorithm::Curve25519, &device_keys.device_id);
        let key = DeviceKey::Curve25519(Curve25519PublicKey::from([7; 32]));
        assert!(device_keys.keys.insert(id, key).is_some());
    }

    /// Someone who can forge Ed25519 keeps the master key that was compared and
    /// brings an ML-DSA key of their own. Going on with that isn't comparing it.
    #[test]
    fn test_a_comparison_is_about_one_identity() {
        let (bob, someone) = (BTreeSet::from([[1; 32]]), BTreeSet::from([[2; 32]]));
        let mut known = HybridIdentity::known_before();
        known.see(&bob);
        known.check();
        assert!(known.is_checked());

        known.see(&someone);
        assert!(known.has_pin_violation() && !known.is_checked());
        known.pin();
        assert!(!known.has_pin_violation());
        assert!(!known.is_checked() && !known.was_compared());
        let note = known.note(user_id!("@bob:example.org")).unwrap();
        assert_eq!(note.checked, Checked::No);

        // Nor is the first one checked again when it comes back.
        known.see(&bob);
        known.pin();
        assert!(!known.is_checked());
    }

    /// What two devices know of the same identity adds up, whoever was later.
    #[test]
    fn test_a_note_about_the_same_identity_takes_nothing_away() {
        let user = user_id!("@bob:example.org");
        let bob = BTreeSet::from([[1; 32]]);
        let (mut phone, mut laptop) = (HybridIdentity::new(), HybridIdentity::new());
        phone.see(&bob);
        phone.check();
        laptop.see(&bob);
        laptop.pin();
        laptop.pin();

        // At most the time of the decision changes.
        phone.take_in(&laptop.note(user).unwrap());
        assert!(phone.is_checked() && phone.since >= laptop.since);
        assert!(laptop.take_in(&phone.note(user).unwrap()));
        assert!(laptop.is_checked());
    }

    /// The server chooses in which order the words of the user's devices come.
    #[test]
    fn test_the_order_of_what_devices_say_changes_nothing() {
        let user = user_id!("@bob:example.org");
        let at = |seconds: u32| MilliSecondsSinceUnixEpoch(UInt::from(seconds) * uint!(1000));
        let mut seed = 7_u32;
        let mut pick = |most: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % most
        };
        const ORDERS: [[usize; 3]; 6] =
            [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        for _ in 0..5_000 {
            let words: [(u8, bool, u32, bool); 3] = std::array::from_fn(|_| {
                (1 + pick(2) as u8, pick(2) == 0, 1 + pick(3), pick(2) == 0)
            });
            let mut before = HybridIdentity::new();
            if pick(2) == 0 {
                before.see(&BTreeSet::from([[1; 32]]));
                before.pin_first(false);
                before.since = at(1 + pick(3));
                before.by_user = pick(2) == 0;
            }
            let after = ORDERS.map(|order| {
                let mut known = before.clone();
                for (turn, one) in order.into_iter().enumerate() {
                    let (who, by_user, since, checked) = words[one];
                    let told = Told {
                        fingerprint: [who; 32],
                        by_user,
                        since: at(since),
                        checked,
                        earlier: vec![[5 + one as u8; 32]; one],
                        who: format!("DEVICE{one}"),
                        through: Vec::new(),
                        at: at(100 + turn as u32),
                    };
                    known.told(user, told);
                }
                (known.pinned, known.checked, known.by_user, known.since, known.disputed, known.earlier)
            });
            assert!(
                after.iter().all(|one| *one == after[0]),
                "{words:?} after {before:?}: {after:?}"
            );
        }
    }

    /// A device of the user turns out to be somebody else's. What it said about
    /// Bob goes with it, and what others said stays.
    #[test]
    fn test_what_a_removed_device_told_us_doesnt_stay() {
        let user = user_id!("@bob:example.org");
        let at = |seconds: u32| MilliSecondsSinceUnixEpoch(UInt::from(seconds) * uint!(1000));
        let says = |device: &str, who: u8, seconds| Told {
            fingerprint: [who; 32],
            by_user: true,
            since: at(seconds),
            checked: true,
            earlier: Vec::new(),
            who: device.to_owned(),
            through: Vec::new(),
            at: MilliSecondsSinceUnixEpoch::now(),
        };
        let out = |device: &str, since| BTreeMap::from([(device.to_owned(), since)]);
        let mut phone = HybridIdentity::new();
        phone.see(&BTreeSet::from([[1; 32]]));
        phone.pin_first(false);
        let alone = phone.clone();
        assert!(phone.told(user, says("LAPTOP", 1, 10)) && phone.is_checked());
        assert!(!phone.told(user, says("LAPTOP", 1, 10)));
        assert_eq!(phone.heard_from().unwrap()[0].0, "LAPTOP");
        let before = phone.clone();
        for n in 0..20 {
            assert!(phone.told(user, says("THIEF", 2 + n % 2, 100 + u32::from(n))));
        }
        assert!(phone.has_pin_violation() && !phone.is_checked());
        // A third one has it from there.
        let relayed = Told { through: phone.heard_from().unwrap(), ..says("TABLET", 3, 119) };
        assert!(phone.told(user, relayed));

        // It was fine until then.
        let now = MilliSecondsSinceUnixEpoch::now();
        let later = MilliSecondsSinceUnixEpoch(now.0 + uint!(60_000));
        assert!(phone.clone().doubt_told(&out("THIEF", later)).is_none());
        assert!(phone.clone().doubt_told(&out("OTHER", at(0))).is_none());
        assert!(phone.doubt_told(&out("THIEF", at(50))).is_some());
        assert!(phone == before && phone.is_checked());
        // Whoever corrects themselves is believed.
        assert!(phone.told(user, Told { checked: false, ..says("LAPTOP", 1, 10) }));
        assert!(!phone.is_checked());
        assert!(phone.doubt_told(&out("LAPTOP", at(0))).is_some() && phone == alone);

        // The user says who it is, and nothing of what the thief said comes with that.
        phone.see(&BTreeSet::from([[3; 32]]));
        assert!(phone.told(user, says("THIEF", 3, 200)) && phone.is_checked());
        phone.pin();
        assert!(phone.doubt_told(&out("THIEF", at(0))).is_some());
        assert!(phone.heard.is_none() && phone.by_user && !phone.is_checked());
        assert!(!phone.has_pin_violation() && phone.pinned == Some([3; 32]));

        // Whom the user knew through another device is somebody from before as well.
        phone.see(&BTreeSet::from([[4; 32]]));
        let far = u32::try_from(u64::from(now.0) / 1000).unwrap();
        assert!(phone.told(user, says("THIEF", 4, far + 100)));
        phone.see(&BTreeSet::from([[5; 32]]));
        phone.pin_as_the_same();
        assert_eq!(phone.earlier, [[3; 32], [4; 32]]);
        assert!(phone.clone().doubt_told(&out("THIEF", later)).is_none());
        assert!(phone.doubt_told(&out("THIEF", at(50))).is_some());
        assert_eq!(phone.earlier, [[3; 32]]);
    }

    /// Somebody gets a new phone and removes the old one. What that one said
    /// before goes on to count, and others can have it from here.
    #[test]
    fn test_what_a_device_told_us_before_it_was_removed_stays() {
        let user = user_id!("@bob:example.org");
        let at = |seconds: u32| MilliSecondsSinceUnixEpoch(UInt::from(seconds) * uint!(1000));
        let says = |device: &str, heard, through: Vec<Source>| Told {
            fingerprint: [1; 32],
            by_user: true,
            since: at(5),
            checked: true,
            earlier: Vec::new(),
            who: device.to_owned(),
            through,
            at: at(heard),
        };
        let out = BTreeMap::from([("OLD".to_owned(), at(20))]);
        let mut phone = HybridIdentity::new();
        phone.see(&BTreeSet::from([[1; 32]]));
        phone.pin_first(false);
        let mut tablet = phone.clone();
        assert!(phone.told(user, says("OLD", 10, Vec::new())));
        // The tablet comes long after that.
        assert!(tablet.told(user, says("PHONE", 50, phone.heard_from().unwrap())));
        for one in [&mut phone, &mut tablet] {
            assert!(one.doubt_told(&out).is_none() && one.is_checked());
        }
        let both = [("OLD".to_owned(), at(10)), ("PHONE".to_owned(), at(50))];
        assert_eq!(tablet.heard_from().unwrap(), both);
        // It turns out that somebody else had it before that already.
        let out = BTreeMap::from([("OLD".to_owned(), at(9))]);
        for one in [&mut phone, &mut tablet] {
            assert!(one.doubt_told(&out).is_some() && !one.is_checked() && one.heard.is_none());
        }

        // One after the other is removed, and what came from the first goes with it.
        assert!(tablet.told(user, says("OLD", 30, vec![("THIEF".to_owned(), at(25))])));
        let out = |who: &str, since| BTreeMap::from([(who.to_owned(), at(since))]);
        assert!(tablet.doubt_told(&out("OLD", 40)).is_none() && tablet.is_checked());
        assert!(tablet.doubt_told(&out("THIEF", 20)).is_some() && !tablet.is_checked());

        // A note says the same. It can be from that device too, so we don't know it ourselves.
        tablet.see(&BTreeSet::from([[1; 32]]));
        let note = Note {
            user: user.to_owned(),
            fingerprint: [1; 32],
            checked: Checked::Yes,
            by_user: true,
            since: at(5),
            earlier: Vec::new(),
        };
        assert!(tablet.told(user, Told { checked: false, ..says("THIEF", 30, Vec::new()) }));
        assert!(tablet.take_in(&note));
        assert!(tablet.told(user, says("THIEF", 31, Vec::new())) || tablet.is_checked());
        assert_eq!(tablet.heard_from().unwrap()[0].0, "THIEF");

        // Nobody hides among many others.
        let many = (0..MOST_HEARD).map(|one| (format!("A{one}"), at(1))).collect();
        let mut laptop = HybridIdentity::new();
        assert!(laptop.told(user, says("THIEF", 30, many)));
        assert!(laptop.heard_from().is_none() && laptop.known_since().is_none());
    }

    /// Whoever has a device of the user says that they had compared somebody
    /// else, at the latest time there is.
    #[test]
    fn test_nobody_has_the_last_word_for_ever() {
        let user = user_id!("@bob:example.org");
        let (bob, someone) = (BTreeSet::from([[1; 32]]), BTreeSet::from([[2; 32]]));
        let (mut phone, mut stolen) = (HybridIdentity::new(), HybridIdentity::new());
        phone.see(&bob);
        phone.pin_first(false);
        stolen.see(&someone);
        stolen.check();
        let mut note = stolen.note(user).unwrap();
        note.since = MilliSecondsSinceUnixEpoch(UInt::MAX);
        assert!(!phone.take_in(&note) && !phone.has_pin_violation());

        // The latest that counts, and the user says a moment later who it is.
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().0);
        note.since = MilliSecondsSinceUnixEpoch(UInt::new(now + TOO_FAR).unwrap());
        assert!(phone.take_in(&note) && phone.has_pin_violation());
        std::thread::sleep(std::time::Duration::from_millis(5));
        phone.pin();
        let mut laptop = stolen.clone();
        laptop.since = MilliSecondsSinceUnixEpoch(UInt::MAX);
        assert!(!phone.take_in(&note));
        for other in [&mut laptop, &mut stolen] {
            assert!(other.take_in(&phone.note(user).unwrap()));
            assert_eq!(other.pinned, Some([1; 32]));
        }

        // What an app from before had taken in.
        phone.since = MilliSecondsSinceUnixEpoch(UInt::MAX);
        phone.pin();
        assert!(!is_never(phone.since, 0));
    }

    /// This device knew Bob. A new phone was shown somebody else, and its clock
    /// is behind. The user says that Bob is still Bob, and that other one never
    /// was him.
    #[test]
    fn test_whom_nobody_was_sure_of_is_nobody_from_before() {
        let user = user_id!("@bob:example.org");
        let (bob, someone) = (BTreeSet::from([[1; 32]]), BTreeSet::from([[2; 32]]));
        let (mut laptop, mut phone) = (HybridIdentity::new(), HybridIdentity::new());
        laptop.see(&bob);
        laptop.pin_first(false);
        phone.see(&someone);
        phone.pin_first(false);
        phone.since = MilliSecondsSinceUnixEpoch(uint!(1_000_000));
        assert!(laptop.take_in(&phone.note(user).unwrap()) && laptop.has_pin_violation());
        laptop.pin_as_the_same();
        assert!(laptop.earlier.is_empty() && !laptop.has_pin_violation());

        // But whoever was there before a new one is.
        laptop.see(&someone);
        laptop.see(&BTreeSet::from([[3; 32]]));
        laptop.pin_as_the_same();
        assert_eq!(laptop.earlier, [[1; 32]]);
    }

    #[async_test]
    async fn test_a_device_with_a_certificate_is_hybrid() {
        let alice = Person::alice().await;
        check_ed25519(&alice.device_keys, &alice);
        let hybrid = alice.check(&alice.device_keys).unwrap();
        assert_eq!(&hybrid.ml_dsa_key, alice.account.ml_dsa_65_key().unwrap().public_key());

        // Servers add a name to it, and it's the same after it was sent.
        let mut json = serde_json::to_value(&alice.device_keys).unwrap();
        json["unsigned"] = json!({ "device_display_name": "Phone" });
        let received: DeviceKeys = serde_json::from_value(json).unwrap();
        assert_eq!(alice.check(&received).unwrap(), hybrid);

        // Another device of hers belongs to the same identity.
        let laptop = Person::with_identity(alice.identity.clone(), device_id!("LAPTOP")).await;
        let other = alice.check(&laptop.device_keys).unwrap();
        assert_eq!(other.fingerprint, hybrid.fingerprint);
        assert_ne!(other.ml_dsa_key, hybrid.ml_dsa_key);

        // A new certificate has other signatures and says the same.
        let again = Person::with_identity(alice.identity.clone(), device_id!("ALICE")).await;
        assert_ne!(again.certificate(), alice.certificate());
        assert_eq!(alice.check(&again.device_keys).unwrap().fingerprint, hybrid.fingerprint);
    }

    #[async_test]
    async fn test_a_device_without_a_certificate_is_not_hybrid() {
        let mut alice = Person::alice().await;
        let signatures = alice.device_keys.signatures.signature_count();
        remove(&mut alice.device_keys);
        assert_eq!(alice.device_keys.signatures.signature_count(), signatures - 1);
        check_ed25519(&alice.device_keys, &alice);
        assert_matches!(alice.check(&alice.device_keys), Err(NotHybrid::NoCertificate));
    }

    #[async_test]
    async fn test_the_ed25519_signatures_have_to_be_right_too() {
        let alice = Person::alice().await;
        let keys = [
            DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, &alice.device_keys.device_id),
            DeviceKeyId::from_parts(
                DeviceKeyAlgorithm::Ed25519,
                alice.self_signing.get_first_key().unwrap().to_base64().as_str().into(),
            ),
        ];

        for key in keys {
            let mut device_keys = alice.device_keys.clone();
            device_keys.signatures.remove(&alice.device_keys.user_id, &key);
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::Ed25519(_)));
        }

        let mut self_signing = alice.self_signing.clone();
        self_signing.as_mut().signatures.clear();
        assert_matches!(
            check(&alice.device_keys, &alice.master, &self_signing),
            Err(NotHybrid::Ed25519(_))
        );
    }

    /// Each half of each signature, made with another key.
    #[async_test]
    async fn test_half_a_signature_is_not_enough() {
        let alice = Person::alice().await;
        let mallory = Person::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
        let good = alice.certificate();
        let other = mallory.certificate();

        let mut identity_ed25519 = good.clone();
        identity_ed25519.identity.ed25519 = other.identity.ed25519;
        let mut identity_ml_dsa = good.clone();
        identity_ml_dsa.identity.ml_dsa = other.identity.ml_dsa.clone();
        for certificate in [identity_ed25519, identity_ml_dsa] {
            let device_keys = alice.with(&certificate.to_base64());
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongIdentity));
        }

        let mut device_ed25519 = good.clone();
        device_ed25519.device.ed25519 = other.device.ed25519;
        let mut device_ml_dsa = good.clone();
        device_ml_dsa.device.ml_dsa = other.device.ml_dsa.clone();
        for certificate in [device_ed25519, device_ml_dsa] {
            let device_keys = alice.with(&certificate.to_base64());
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));
        }
    }

    /// A signature for one purpose is none for another.
    #[async_test]
    async fn test_the_statements_can_not_trade_places() {
        let alice = Person::alice().await;
        let mut certificate = alice.certificate();
        std::mem::swap(&mut certificate.identity, &mut certificate.device);
        let device_keys = alice.with(&certificate.to_base64());
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongIdentity));
    }

    #[async_test]
    async fn test_parts_of_two_certificates_do_not_mix() {
        let alice = Person::alice().await;
        let laptop = Person::with_identity(alice.identity.clone(), device_id!("LAPTOP")).await;
        let mallory = Person::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
        let good = alice.certificate();

        // The certificate of her other device, or only its part about the device.
        let mut mixed = good.clone();
        mixed.device_key = laptop.certificate().device_key;
        mixed.device = laptop.certificate().device;
        for certificate in [laptop.certificate(), mixed] {
            let device_keys = alice.with(&certificate.to_base64());
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));
        }

        // The part about the identity, from someone else.
        let mut mixed = good.clone();
        mixed.master = mallory.certificate().master;
        mixed.self_signing = mallory.certificate().self_signing;
        mixed.identity = mallory.certificate().identity;
        for certificate in [mallory.certificate(), mixed] {
            let device_keys = alice.with(&certificate.to_base64());
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongIdentity));
        }

        // Her own identity, stated with another self-signing key or device key.
        let mut mixed = good.clone();
        mixed.self_signing = mallory.certificate().self_signing;
        let device_keys = alice.with(&mixed.to_base64());
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongIdentity));
        let mut mixed = good;
        mixed.device_key = mallory.certificate().device_key;
        let device_keys = alice.with(&mixed.to_base64());
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));
    }

    /// The same self-signing key under two master keys. What it said about a
    /// device below one of them doesn't count below the other.
    #[async_test]
    async fn test_a_device_belongs_to_one_identity() {
        let alice = Person::alice().await;
        let identity = PrivateCrossSigningIdentity::new(alice.device_keys.user_id.clone());
        let seed = alice.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed();
        identity.import_secrets_unchecked(None, Some(&seed), None).await.unwrap();
        let other = Person::with_identity(identity, device_id!("ALICE")).await;
        assert_eq!(other.certificate().self_signing, alice.certificate().self_signing);

        let mut mixed = other.certificate();
        mixed.device_key = alice.certificate().device_key;
        mixed.device = alice.certificate().device;
        let device_keys = alice.with(&mixed.to_base64());
        assert_matches!(other.check(&device_keys), Err(NotHybrid::WrongDevice));
    }

    #[async_test]
    async fn test_a_certificate_is_for_one_person_and_device() {
        let alice = Person::alice().await;
        let bob = Person::new(user_id!("@bob:example.org"), device_id!("ALICE")).await;

        assert_matches!(alice.check(&bob.device_keys), Err(NotHybrid::OtherUser));
        assert_matches!(
            check(&bob.device_keys, &bob.master, &alice.self_signing),
            Err(NotHybrid::OtherUser)
        );
        let device_keys = bob.with(&alice.certificate().to_base64());
        assert_matches!(bob.check(&device_keys), Err(NotHybrid::WrongIdentity));

        // Under the name of another device it isn't looked at.
        let laptop = Person::with_identity(alice.identity.clone(), device_id!("LAPTOP")).await;
        let mut device_keys = alice.device_keys.clone();
        remove(&mut device_keys);
        device_keys.signatures.add_signature(
            device_keys.user_id.clone(),
            entry(&laptop.device_keys.device_id),
            Signature::Other(laptop.certificate().to_base64()),
        );
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::NoCertificate));
    }

    /// Someone who has all of Alice's Ed25519 keys, but not the seeds they
    /// come from, can't use her certificate for anything else.
    #[async_test]
    async fn test_ed25519_alone_changes_nothing() {
        let alice = Person::alice().await;

        let device_keys = alice.signed_again(other_curve25519).await;
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));
        let device_keys = alice.signed_again(|keys| keys.algorithms.clear()).await;
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));

        // They can make a certificate with ML-DSA keys of their own. By itself it's valid, and
        // only the fingerprint tells. So whoever relies on a certificate has to remember that.
        let master = Ed25519SecretKey::from_base64(
            &alice.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
        )
        .unwrap();
        let self_signing = Ed25519SecretKey::from_base64(
            &alice.identity.self_signing_key.lock().await.as_ref().unwrap().export_seed(),
        )
        .unwrap();
        let mallory = Ed25519SecretKey::new();
        let [their_master, their_self_signing] =
            [&master, &self_signing].map(|ed25519| HybridSigner::with_other_key(ed25519, &mallory));
        let mut device_keys = alice.signed_again(other_curve25519).await;
        certify(
            &mut device_keys,
            &mallory.ml_dsa_65(MlDsaRole::Device),
            &their_master,
            &their_self_signing,
        )
        .unwrap();
        assert_ne!(
            alice.check(&device_keys).unwrap().fingerprint,
            alice.check(&alice.device_keys).unwrap().fingerprint
        );

        // The same holds for what they say about a room in her name.
        let (room, words) = (ruma::room_id!("!room:example.org"), "Mallory belongs here");
        let user = alice.master.user_id();
        let signed_by = |signature: &str| {
            who_signed(room, words, signature, &alice.master, &alice.self_signing)
        };
        let hers = alice.identity.sign_words(room, words).await.unwrap();
        let real = alice.check(&alice.device_keys).unwrap().fingerprint;
        assert_eq!(signed_by(&hers), Some(real));
        let theirs =
            sign_words(user, room, words, &their_master, &their_self_signing).unwrap();
        assert_ne!(signed_by(&theirs).unwrap(), real);
        // The fingerprint names her master key alone. So they could put that beside a self-signing key of their own.
        let her_master = alice.certificate().master.clone();
        let identity = identity_statement(
            user,
            (&master.public_key(), &her_master),
            (&self_signing.public_key(), their_self_signing.ml_dsa.public_key()),
        );
        let borrowed = SignedWords {
            master: her_master,
            self_signing: their_self_signing.ml_dsa.public_key().clone(),
            identity: their_master.sign(&identity).unwrap(),
            words: their_self_signing
                .sign(&words_statement(user, &identity, room, words))
                .unwrap(),
        };
        assert_eq!(signed_by(&base64_encode(borrowed.to_bytes())), None);
        // Nor can they put their words under the part that names her.
        let words_only = |text: &str| {
            let bytes = base64_decode(text).unwrap();
            let (names, words) = bytes.split_at(bytes.len() - HybridSignature::LENGTH);
            (names.to_vec(), words.to_vec())
        };
        let mixed = [words_only(&hers).0, words_only(&theirs).1].concat();
        assert_eq!(signed_by(&base64_encode(mixed)), None);
    }

    #[async_test]
    async fn test_only_the_exact_format_is_read() {
        let alice = Person::alice().await;
        let bytes = alice.certificate().to_bytes();
        assert_eq!(bytes.len(), 12_603);
        assert_eq!(Certificate::LENGTH, bytes.len());
        let text = base64_encode(&bytes);

        let longer = [&bytes[..], &[0]].concat();
        let version = [&[3], &bytes[1..]].concat();
        for bytes in [&[][..], &bytes[1..], &bytes[..12_602], &longer, &version] {
            let device_keys = alice.with(&base64_encode(bytes));
            assert_matches!(alice.check(&device_keys), Err(NotHybrid::Unreadable));
        }
        for text in [
            String::new(),
            format!("{text}="),
            format!("{text} "),
            format!("{text}AA"),
            text.replace('+', "-"),
            "ä".repeat(8402),
        ] {
            assert_matches!(alice.check(&alice.with(&text)), Err(NotHybrid::Unreadable));
        }
        alice.check(&alice.with(&text)).unwrap();

        // The version is part of what is signed.
        let first_version = [&[FIRST_VERSION], &bytes[1..]].concat();
        let device_keys = alice.with(&base64_encode(&first_version));
        assert_matches!(alice.check(&device_keys), Err(NotHybrid::WrongDevice));
    }

    /// One change anywhere, and nonsense of every length.
    #[async_test]
    async fn test_no_other_bytes_are_a_certificate() {
        let alice = Person::alice().await;
        let bytes = alice.certificate().to_bytes();
        let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(200));

        runner
            .run(&(0..bytes.len(), 1u8..), |(at, flip)| {
                let mut changed = bytes.clone();
                changed[at] ^= flip;
                let device_keys = alice.with(&base64_encode(&changed));
                prop_assert!(alice.check(&device_keys).is_err());
                Ok(())
            })
            .unwrap();
        runner
            .run(&(any::<[u8; 32]>(), 0..=1 + 2 * bytes.len()), |(pattern, length)| {
                let mut nonsense: Vec<u8> = pattern.into_iter().cycle().take(length).collect();
                nonsense.first_mut().into_iter().for_each(|version| *version = VERSION);
                let device_keys = alice.with(&base64_encode(&nonsense));
                prop_assert!(alice.check(&device_keys).is_err());
                Ok(())
            })
            .unwrap();
        runner
            .run(&any::<String>(), |text| {
                prop_assert!(alice.check(&alice.with(&text)).is_err());
                Ok(())
            })
            .unwrap();
    }

    /// A certificate that stays valid. `contrib/check_certificate.py` in this
    /// crate checks it without this code.
    #[derive(Serialize, Deserialize)]
    struct Stored {
        master_seed: String,
        self_signing_seed: String,
        fingerprint: String,
        device_ml_dsa_key: String,
        master_key: MasterPubkey,
        self_signing_key: SelfSigningPubkey,
        device_keys: DeviceKeys,
        /// A one-time key and a fallback key.
        #[serde(default)]
        one_time_keys: Vec<Value>,
    }

    #[test]
    fn stored_certificates_stay_valid() {
        let stored: Stored =
            serde_json::from_str(include_str!("testdata/certificate.json")).unwrap();
        let hybrid =
            check(&stored.device_keys, &stored.master_key, &stored.self_signing_key).unwrap();
        assert_eq!(base64_encode(hybrid.fingerprint), stored.fingerprint);
        assert_eq!(hybrid.ml_dsa_key.to_base64(), stored.device_ml_dsa_key);
        assert!(hybrid.signs_keys);

        assert_eq!(stored.one_time_keys.len(), 2);
        for key in stored.one_time_keys {
            let key = Raw::new(&key).unwrap().cast_unchecked();
            let OneTimeKey::SignedKey(key) =
                OneTimeKey::deserialize(one_time_key_algorithm(), &key).unwrap();
            key.verify_with_ml_dsa(&stored.device_keys, &hybrid.ml_dsa_key).unwrap();
            stored.device_keys.has_signed(&key).unwrap();
        }
    }

    /// Both of its signatures are right, and it still doesn't count: whoever
    /// kept it could show the device without what its newer one promises.
    #[test]
    fn a_certificate_of_the_first_version_doesnt_count() {
        let stored: Stored =
            serde_json::from_str(include_str!("testdata/certificate_1.json")).unwrap();
        assert_matches!(
            check(&stored.device_keys, &stored.master_key, &stored.self_signing_key),
            Err(NotHybrid::FirstVersion)
        );
    }

    /// Run by hand to make the file anew. That is only right together with a
    /// new version of the certificate.
    #[async_test]
    #[ignore = "writes a file"]
    async fn test_write_certificate() {
        let mut alice = Person::alice().await;
        let hybrid = alice.check(&alice.device_keys).unwrap();
        alice.account.update_key_counts(&BTreeMap::new(), Some(&[]), true);
        let (_, one_time_keys, fallback_keys) = alice.account.keys_for_upload();
        let one_time_keys = [one_time_keys, fallback_keys]
            .into_iter()
            .filter_map(|keys| {
                keys.into_iter().find(|(id, _)| id.algorithm() == one_time_key_algorithm())
            })
            .map(|(_, key)| key.deserialize_as_unchecked().unwrap())
            .collect();
        let stored = Stored {
            master_seed: alice.identity.master_key.lock().await.as_ref().unwrap().export_seed(),
            self_signing_seed: alice
                .identity
                .self_signing_key
                .lock()
                .await
                .as_ref()
                .unwrap()
                .export_seed(),
            fingerprint: base64_encode(hybrid.fingerprint),
            device_ml_dsa_key: hybrid.ml_dsa_key.to_base64(),
            master_key: alice.master,
            self_signing_key: alice.self_signing,
            device_keys: alice.device_keys,
            one_time_keys,
        };
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/identities/testdata/certificate.json");
        std::fs::write(path, serde_json::to_string_pretty(&stored).unwrap() + "\n").unwrap();
    }
}
