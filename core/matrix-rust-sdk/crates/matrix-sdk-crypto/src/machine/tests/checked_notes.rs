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

//! Tests for the sealed notes about whose identity the user has compared.

use std::collections::BTreeMap;

use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    MilliSecondsSinceUnixEpoch, TransactionId, UserId,
    api::client::keys::get_keys::v3::Response, device_id, serde::Raw, user_id,
};
use serde_json::{Value, json};
use vodozemac::base64_encode;

use super::signed_sessions::{Person, alice, bob};
use crate::{
    OtherUserIdentity, OtherUserIdentityData, UserIdentity,
    identities::certificate::testing::require_certificates,
    machine::checked_notes::{CHECKED_NOTE_PREFIX, KnownAs, NoteKeys},
};

/// An account's data on the server.
type Data = BTreeMap<String, Raw<Value>>;

/// The server shows this person's device and identity, with this master key.
async fn show(whom: &Person, master_key: &Value, certificate: bool, to: &Person) {
    to.machine.update_tracked_users([whom.user()]).await.unwrap();
    show_untracked(whom, master_key, certificate, to).await;
}

async fn show_untracked(whom: &Person, master_key: &Value, certificate: bool, to: &Person) {
    let public = whom.identity.to_public_identity().await.unwrap();
    let keys = whom.device_keys(certificate).await;
    let response = ruma_response_from_json::<Response>(&json!({
        "device_keys": { whom.user(): { keys.device_id.as_str(): keys } },
        "master_keys": { whom.user(): master_key },
        "self_signing_keys": { whom.user(): public.self_signing_key() },
        "user_signing_keys": { whom.user(): public.user_signing_key() },
    }));
    to.machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
}

async fn master_key(of: &Person) -> Value {
    json!(of.identity.to_public_identity().await.unwrap().master_key())
}

/// The master key with a signature by someone's user-signing key. An Ed25519 key
/// is enough to make it.
async fn signed_by(by: &Person, whom: &Person) -> Value {
    let data = OtherUserIdentityData::from_private(&whom.identity).await;
    let key = by.identity.user_signing_key.lock().await;
    json!(key.as_ref().unwrap().sign_user(&data).unwrap())
}

async fn identity(who: &Person, whom: &UserId) -> OtherUserIdentity {
    who.machine.get_identity(whom, None).await.unwrap().unwrap().other().unwrap()
}

/// What the app does when notes come. Returns how many notes it sends.
async fn exchange(who: &Person, data: &mut Data) -> usize {
    who.machine.look_at_checked_notes_again().await;
    exchange_new(who, data).await
}

/// What it does after each sync and each answer with keys.
async fn exchange_new(who: &Person, data: &mut Data) -> usize {
    let mut sent = 0;
    for (user, event_type) in who.machine.checked_notes_to_look_at().await.unwrap() {
        assert!(event_type.starts_with(CHECKED_NOTE_PREFIX) && !event_type.contains("bob"));
        let note = who.machine.exchange_checked_note(&user, data.get(&event_type)).await.unwrap();
        if let Some(note) = note {
            data.insert(event_type, note);
            sent += 1;
        }
    }
    sent
}

/// Alice, who knows her own keys.
async fn alice_herself() -> Person {
    let alice = Person::new(alice()).await;
    show(&alice, &master_key(&alice).await, true, &alice).await;
    alice
}

async fn her_laptop(alice: &Person) -> Person {
    let laptop = alice.another_device(device_id!("LAPTOP")).await;
    show(alice, &master_key(alice).await, true, &laptop).await;
    laptop
}

/// Alice compares with Bob, and the server shows her signature.
async fn compare(alice: &Person, bob: &Person) {
    show(bob, &master_key(bob).await, true, alice).await;
    let request = identity(alice, bob.user()).await.verify().await.unwrap();
    assert!(request.signed_keys.contains_key(bob.user()));
    show(bob, &signed_by(alice, bob).await, true, alice).await;
}

#[async_test]
async fn test_a_comparison_needs_a_note_on_each_device() {
    require_certificates();
    let (mut alice, bob) = (alice_herself().await, Person::new(bob()).await);
    compare(&alice, &bob).await;
    assert!(identity(&alice, bob.user()).await.is_verified());
    assert!(!identity(&alice, bob.user()).await.was_verified_without_ml_dsa());
    let mut data = Data::new();
    assert_eq!(exchange(&alice, &mut data).await, 1);
    // The server shows it, and there's nothing to add.
    assert_eq!(exchange(&alice, &mut data).await, 0);
    alice.restart().await;
    assert!(identity(&alice, bob.user()).await.is_verified());
    assert_eq!(exchange(&alice, &mut data).await, 0);

    // On her next device the signature alone says nothing.
    let laptop = her_laptop(&alice).await;
    show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    let before = identity(&laptop, bob.user()).await;
    assert!(!before.is_verified() && !before.has_verification_violation());
    assert_eq!(exchange(&laptop, &mut data).await, 0);
    assert!(identity(&laptop, bob.user()).await.is_verified());

    // The note alone doesn't either.
    let tablet = alice.another_device(device_id!("TABLET")).await;
    show(&alice, &master_key(&alice).await, true, &tablet).await;
    show(&bob, &master_key(&bob).await, true, &tablet).await;
    exchange(&tablet, &mut data).await;
    assert!(!identity(&tablet, bob.user()).await.is_verified());
}

/// The app asks for the keys of people without following them, for instance to
/// show who they are.
#[async_test]
async fn test_notes_about_people_who_are_not_tracked() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    compare(&alice, &bob).await;
    let mut data = Data::new();
    assert_eq!(exchange_new(&alice, &mut data).await, 1);

    // The laptop has no keys for the notes yet.
    let laptop = her_laptop(&alice).await;
    let seed = laptop.machine.store().private_identity().lock().await.clone();
    laptop.machine.store().private_identity().lock().await.user_signing_key = Default::default();
    show_untracked(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    assert_eq!(exchange_new(&laptop, &mut data).await, 0);
    assert!(!identity(&laptop, bob.user()).await.is_verified());
    *laptop.machine.store().private_identity().lock().await = seed;
    assert_eq!(exchange_new(&laptop, &mut data).await, 0);
    assert!(identity(&laptop, bob.user()).await.is_verified());

    // The keys are the same as before, and only the note is new.
    let tablet = her_laptop(&alice).await;
    show_untracked(&bob, &signed_by(&alice, &bob).await, true, &tablet).await;
    assert_eq!(exchange_new(&tablet, &mut Data::new()).await, 1);
    assert!(!identity(&tablet, bob.user()).await.is_verified());
    assert!(tablet.machine.checked_notes_to_look_at().await.unwrap().is_empty());
    show_untracked(&bob, &signed_by(&alice, &bob).await, true, &tablet).await;
    assert_eq!(exchange_new(&tablet, &mut data).await, 0);
    assert!(identity(&tablet, bob.user()).await.is_verified());
}

/// A new device writes its note before the server has shown it the one that's
/// there. The device that knows more writes that one again.
#[async_test]
async fn test_a_note_that_was_replaced_comes_back() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    compare(&alice, &bob).await;
    let mut data = Data::new();
    assert_eq!(exchange(&alice, &mut data).await, 1);
    // Until the server shows it, once is enough.
    assert_eq!(exchange(&alice, &mut Data::new()).await, 0);
    assert_eq!(exchange(&alice, &mut data).await, 0);

    let laptop = her_laptop(&alice).await;
    show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    let mut empty = Data::new();
    assert_eq!(exchange(&laptop, &mut empty).await, 1);
    data = empty;
    assert_eq!(exchange(&alice, &mut data).await, 1);
    assert!(identity(&alice, bob.user()).await.is_verified());
    assert_eq!(exchange(&laptop, &mut data).await, 0);
    assert!(identity(&laptop, bob.user()).await.is_verified());
}

/// Someone can sign with Alice's Ed25519 keys, and the server shows it.
#[async_test]
async fn test_a_signature_alone_marks_nobody_as_checked() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    show(&bob, &master_key(&bob).await, true, &alice).await;
    let mut data = Data::new();
    exchange(&alice, &mut data).await;

    show(&bob, &signed_by(&alice, &bob).await, true, &alice).await;
    exchange(&alice, &mut data).await;
    let laptop = her_laptop(&alice).await;
    show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    exchange(&laptop, &mut data).await;
    for device in [&alice, &laptop] {
        let bob = identity(device, bob.user()).await;
        assert!(!bob.is_verified());
        // Nor does it keep her from writing to him.
        assert!(!bob.has_verification_violation() && !bob.identity_needs_user_approval());
    }
}

/// The server changes a note, or shows another one in its place.
#[async_test]
async fn test_only_the_right_note_counts() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    let carol = Person::new(user_id!("@carol:localhost")).await;
    compare(&alice, &bob).await;
    compare(&alice, &carol).await;
    let mut data = Data::new();
    assert_eq!(exchange(&alice, &mut data).await, 2);

    let keys = |person: &Person| {
        let seed = person.identity.user_signing_key.clone();
        async move { NoteKeys::new(&seed.lock().await.as_ref().unwrap().export_seed()).unwrap() }
    };
    let bobs = keys(&alice).await.event_type(bob.user());
    let carols = keys(&alice).await.event_type(carol.user());
    let good = data[&bobs].clone();
    let change = |name: &str, change: &dyn Fn(String) -> String| {
        let mut note: Value = good.deserialize_as_unchecked().unwrap();
        note[name] = change(note[name].as_str().unwrap().to_owned()).into();
        Raw::new(&note).unwrap()
    };
    let flip = |text: String| {
        let first = if text.starts_with('A') { "B" } else { "A" };
        format!("{first}{}", &text[1..])
    };
    // Made with other keys, as whoever lacks the seed would have to.
    let note = identity(&alice, bob.user()).await.hybrid().note(bob.user()).unwrap();
    let forged = keys(&bob).await.seal(&note).unwrap();

    let bad = [
        None,
        Some(data[&carols].clone()),
        Some(change("ciphertext", &flip)),
        Some(change("nonce", &flip)),
        Some(change("ciphertext", &|_| String::new())),
        Some(Raw::new(&json!({})).unwrap()),
        Some(forged),
    ];
    for (number, bad) in bad.into_iter().enumerate() {
        let laptop = her_laptop(&alice).await;
        show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
        let mut data = Data::new();
        data.extend(bad.map(|bad| (bobs.clone(), bad)));
        // It writes down what it knows itself, and that's no comparison.
        assert_eq!(exchange(&laptop, &mut data).await, 1);
        assert!(!identity(&laptop, bob.user()).await.is_verified(), "{number}");
    }
    let laptop = her_laptop(&alice).await;
    show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    let mut data = Data::from([(bobs, good)]);
    assert_eq!(exchange(&laptop, &mut data).await, 0);
    assert!(identity(&laptop, bob.user()).await.is_verified());
}

/// A new device starts with what the others have seen, and not with whatever the
/// server shows first.
#[async_test]
async fn test_a_new_device_knows_whom_the_others_have_seen() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    show(&bob, &master_key(&bob).await, true, &alice).await;
    let mut data = Data::new();
    exchange(&alice, &mut data).await;

    let false_bob = Person::new(bob.user()).await;
    let laptop = her_laptop(&alice).await;
    show(&false_bob, &master_key(&false_bob).await, true, &laptop).await;
    assert!(!identity(&laptop, bob.user()).await.identity_needs_user_approval());
    assert_eq!(exchange(&laptop, &mut data).await, 0);
    assert!(identity(&laptop, bob.user()).await.identity_needs_user_approval());

    // Bob did begin anew, and Alice accepts it there. Then her phone needn't ask her again.
    show(&false_bob, &master_key(&false_bob).await, true, &alice).await;
    assert!(identity(&alice, bob.user()).await.identity_needs_user_approval());
    let older = data.clone();
    let name = identity(&laptop, bob.user()).await.name().unwrap();
    assert!(identity(&laptop, bob.user()).await.pin_if_shown(&name, true).await.unwrap());
    assert_eq!(exchange(&laptop, &mut data).await, 1);
    assert_eq!(exchange(&alice, &mut data).await, 0);
    assert!(!identity(&alice, bob.user()).await.identity_needs_user_approval());

    // An older note takes nothing back.
    for device in [&alice, &laptop] {
        exchange(device, &mut older.clone()).await;
        assert!(!identity(device, bob.user()).await.identity_needs_user_approval());
    }

    // Of two decisions the later one counts, whatever the server shows again.
    let older = data.clone();
    for device in [&alice, &laptop] {
        show(&bob, &master_key(&bob).await, true, device).await;
    }
    let name = identity(&alice, bob.user()).await.name().unwrap();
    assert!(identity(&alice, bob.user()).await.pin_if_shown(&name, true).await.unwrap());
    assert_eq!(exchange(&alice, &mut data).await, 1);
    assert_eq!(exchange(&laptop, &mut data).await, 0);
    for device in [&alice, &laptop] {
        exchange(device, &mut older.clone()).await;
        assert!(!identity(device, bob.user()).await.identity_needs_user_approval());
    }
}

/// Bob was compared, and then the identity became another one. A new device says
/// so, too.
#[async_test]
async fn test_a_new_device_knows_who_was_checked() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    compare(&alice, &bob).await;
    let mut data = Data::new();
    exchange(&alice, &mut data).await;
    let false_bob = Person::new(bob.user()).await;
    let laptop = her_laptop(&alice).await;
    show(&false_bob, &signed_by(&alice, &false_bob).await, true, &laptop).await;
    exchange(&laptop, &mut data).await;
    let shown = identity(&laptop, bob.user()).await;
    assert!(!shown.is_verified() && shown.has_verification_violation());
}

/// They compared before there were certificates.
#[async_test]
async fn test_a_comparison_from_before_carries_over() {
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    let carol = Person::new(user_id!("@carol:localhost")).await;
    show(&bob, &signed_by(&alice, &bob).await, false, &alice).await;
    show(&carol, &master_key(&carol).await, false, &alice).await;
    assert!(identity(&alice, bob.user()).await.is_verified());
    require_certificates();
    let mut data = Data::new();
    // Nothing to say about people without a certificate.
    assert_eq!(exchange(&alice, &mut data).await, 0);
    assert!(identity(&alice, bob.user()).await.is_verified());

    // Her new device has seen him already, and can't know about the comparison.
    let laptop = her_laptop(&alice).await;
    show(&bob, &signed_by(&alice, &bob).await, true, &laptop).await;
    assert_eq!(exchange(&laptop, &mut data).await, 1);
    assert!(!identity(&laptop, bob.user()).await.is_verified());
    exchange(&alice, &mut data).await;
    assert!(identity(&alice, bob.user()).await.is_verified());

    // The certificates come. A signature that comes with them is too late.
    show(&bob, &signed_by(&alice, &bob).await, true, &alice).await;
    show(&carol, &signed_by(&alice, &carol).await, true, &alice).await;
    let shown = identity(&alice, bob.user()).await;
    assert!(shown.is_verified() && shown.was_verified_without_ml_dsa());
    assert!(!identity(&alice, carol.user()).await.is_verified());

    // The other device learns of it, and of the next comparison.
    assert_eq!(exchange(&alice, &mut data).await, 2);
    exchange(&laptop, &mut data).await;
    let shown = identity(&laptop, bob.user()).await;
    assert!(shown.is_verified() && shown.was_verified_without_ml_dsa());
    compare(&laptop, &bob).await;
    assert_eq!(exchange(&laptop, &mut data).await, 1);
    exchange(&alice, &mut data).await;
    for device in [&alice, &laptop] {
        let shown = identity(device, bob.user()).await;
        assert!(shown.is_verified() && !shown.was_verified_without_ml_dsa());
    }
}

/// What the app stored before has no word about it.
#[async_test]
async fn test_stored_identities_are_from_before() {
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    show(&bob, &signed_by(&alice, &bob).await, false, &alice).await;
    let mut stored = json!(
        alice.machine.get_identity(bob.user(), None).await.unwrap().unwrap().other().unwrap().inner
    );
    for field in ["checked", "by_user", "since"] {
        stored["hybrid"].as_object_mut().unwrap().remove(field).unwrap();
    }
    let stored: OtherUserIdentityData = serde_json::from_value(stored).unwrap();
    let own = alice.machine.get_identity(alice.user(), None).await.unwrap().unwrap().own().unwrap();
    assert!(own.is_identity_signed(&stored));
}

/// Recomputed with Python: HMAC and HKDF with SHA-256 from its standard library.
#[test]
fn test_the_name_of_a_note() {
    let keys = NoteKeys::new(&base64_encode([7; 32])).unwrap();
    assert_eq!(
        keys.event_type(bob()),
        "io.github.orion2809.checked.cf85538edf2c7cc62a57ec8983790052"
    );
}

/// The phone says as whom it knows Bob, and the laptop saw somebody else first.
#[async_test]
async fn test_what_an_own_device_says_counts_more_than_the_first_look() {
    require_certificates();
    let (alice, other) = (alice_herself().await, Person::new(bob()).await);
    show(&other, &master_key(&other).await, true, &alice).await;
    let seen = identity(&alice, bob()).await;
    let name = seen.name().unwrap();
    assert!(!seen.identity_needs_user_approval());
    let (mut at, long_ago) = (0, 1_000_000);
    let mut knows = async |name: &str, by_user: bool| {
        at += 1;
        alice.machine.know_as(bob(), name, by_user, long_ago + at, false, &[], "OTHER", &[], 1).await.unwrap()
    };
    let is_changed = async || identity(&alice, bob()).await.identity_needs_user_approval();

    // The same one, somebody without keys here, and no name at all.
    let eve = user_id!("@eve:localhost");
    assert_eq!(knows(&name, false).await, KnownAs::TheSame);
    let hers = alice.machine.know_as(eve, &name, false, long_ago, false, &[], "OTHER", &[], 1).await.unwrap();
    assert_eq!(hers, KnownAs::NobodyYet);
    assert_eq!(knows("Bob", false).await, KnownAs::NobodyYet);
    assert!(!is_changed().await);

    // A device that has just come, and was shown somebody else.
    let real = base64_encode([7; 32]);
    let later = u64::from(MilliSecondsSinceUnixEpoch::now().get()) + 60_000;
    let newer = alice.machine.know_as(bob(), &real, false, later, false, &[], "OTHER", &[], 1).await.unwrap();
    assert_eq!(newer, KnownAs::KnownBetterHere);
    assert!(!is_changed().await);

    assert_eq!(knows(&real, false).await, KnownAs::SomebodyElseIsShown);
    assert!(is_changed().await);
    assert_eq!(knows(&real, false).await, KnownAs::TheSame);
    // The phone went on with a new identity of his, and this is it.
    assert_eq!(knows(&name, true).await, KnownAs::TheSame);
    assert!(!is_changed().await);

    // What the user decides here stands.
    assert_eq!(knows(&real, true).await, KnownAs::SomebodyElseIsShown);
    assert!(identity(&alice, bob()).await.pin_if_shown(&name, true).await.unwrap());
    for by_user in [true, false] {
        assert_eq!(knows(&real, by_user).await, KnownAs::KnownBetterHere);
    }
    assert!(!is_changed().await);
}

/// A new phone whose clock is behind was shown somebody else, and says that it
/// knows him for longer. Then the server shows that one to the laptop, too.
#[async_test]
async fn test_no_clock_says_who_somebody_is() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    let false_bob = Person::new(bob.user()).await;
    let (laptop, phone) = (her_laptop(&alice).await, her_laptop(&alice).await);
    for (who, to) in [(&bob, &laptop), (&false_bob, &phone)] {
        show(who, &master_key(who).await, true, to).await;
    }
    let false_name = identity(&phone, bob.user()).await.name().unwrap();
    let hears = async |by_user: bool, since: u64| {
        let machine = &laptop.machine;
        machine.know_as(bob.user(), &false_name, by_user, since, false, &[], "OTHER", &[], 1).await.unwrap()
    };
    assert_eq!(hears(false, 1_000_000).await, KnownAs::SomebodyElseIsShown);
    show(&false_bob, &master_key(&false_bob).await, true, &laptop).await;
    for _ in 0..2 {
        assert!(identity(&laptop, bob.user()).await.identity_needs_user_approval());
        hears(false, 1_000_000).await;
    }

    // Only the user says so, here or there.
    hears(true, 2_000_000).await;
    assert!(!identity(&laptop, bob.user()).await.identity_needs_user_approval());
}

/// A removed device keeps the keys that seal the notes. With the server's help
/// it can say that somebody else is Bob, and that Alice compared with them.
#[async_test]
async fn test_the_notes_of_a_removed_device_change_nothing() {
    require_certificates();
    for hears_late in [false, true] {
        let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
        compare(&alice, &bob).await;
        let mut data = Data::new();
        exchange(&alice, &mut data).await;
        let stolen = her_laptop(&alice).await;
        let false_bob = Person::new(bob.user()).await;
        compare(&stolen, &false_bob).await;
        exchange(&stolen, &mut data).await;
        let removed = MilliSecondsSinceUnixEpoch::now();
        let out = [device_id!("LAPTOP").to_owned()];
        let signed = signed_by(&alice, &false_bob).await;

        let device = her_laptop(&alice).await;
        show(&bob, &signed_by(&alice, &bob).await, true, &device).await;
        let name = identity(&device, bob.user()).await.name().unwrap();
        for one in [&alice, &device] {
            if !hears_late {
                one.machine.store().keep_out(alice.user(), &out).await.unwrap();
            }
            show(&false_bob, &signed, true, one).await;
            exchange(one, &mut data).await;
            let shown = identity(one, bob.user()).await;
            assert_eq!(shown.is_verified(), hears_late);
            // It's nothing that this one knows itself, so it doesn't tell the others.
            assert_eq!(UserIdentity::from(shown).known_since().is_none(), hears_late);

            one.machine.store().keep_out(alice.user(), &out).await.unwrap();
            let who = one.machine.doubt_notes(removed).await.unwrap();
            assert_eq!(who.len(), usize::from(hears_late));
            exchange(one, &mut data).await;
            let shown = identity(one, bob.user()).await;
            assert!(!shown.is_verified() && shown.identity_needs_user_approval());
        }

        // The phone says it itself, and the server shows him again.
        show(&bob, &signed_by(&alice, &bob).await, true, &device).await;
        assert!(!identity(&device, bob.user()).await.is_verified());
        let since = 1_000_000;
        device.machine.know_as(bob.user(), &name, true, since, true, &[], "OTHER", &[], 1).await.unwrap();
        assert!(identity(&device, bob.user()).await.is_verified());
    }
}

/// Bob has a new identity, and the user goes on with him on the phone. The
/// server had shown the laptop somebody else first. The laptop hears who he was
/// before, and the one that it was shown isn't among them.
#[async_test]
async fn test_only_who_he_was_before_is_still_him() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    let (new_bob, mallory) = (Person::new(bob.user()).await, Person::new(bob.user()).await);
    let (laptop, tablet) = (her_laptop(&alice).await, her_laptop(&alice).await);
    show(&mallory, &master_key(&mallory).await, true, &laptop).await;
    let false_one = identity(&laptop, bob.user()).await.name().unwrap();
    show(&bob, &master_key(&bob).await, true, &tablet).await;
    show(&bob, &master_key(&bob).await, true, &alice).await;
    let first = identity(&alice, bob.user()).await.name().unwrap();
    for one in [&alice, &laptop] {
        show(&new_bob, &master_key(&new_bob).await, true, one).await;
    }
    show(&new_bob, &master_key(&new_bob).await, true, &tablet).await;
    let name = identity(&alice, bob.user()).await.name().unwrap();
    assert!(identity(&alice, bob.user()).await.pin_if_shown(&name, true).await.unwrap());

    let known = async |one: &Person| {
        let known = one.machine.get_identity(bob.user(), None).await.unwrap().unwrap();
        (known.known_as().unwrap(), known.earlier())
    };
    assert_eq!(known(&alice).await, (name.clone(), vec![first.clone()]));
    assert_eq!(known(&tablet).await, (first.clone(), vec![]));
    let of_alice = alice.machine.get_identity(bob.user(), None).await.unwrap().unwrap();
    let (by_user, since, checked) = of_alice.known_since().unwrap();
    assert!(by_user);
    let earlier = of_alice.earlier();
    for one in [&laptop, &tablet] {
        let hears = one.machine.know_as(bob.user(), &name, by_user, since, checked, &earlier, "OTHER", &[], 1);
        assert_eq!(hears.await.unwrap(), KnownAs::TheSame);
        assert_eq!(known(one).await, (name.clone(), vec![first.clone()]));
    }

    // Somebody who knew the new one all along doesn't take in whom another device had taken for him.
    let false_ones = [false_one];
    let hears = laptop.machine.know_as(bob.user(), &name, true, since + 1, false, &false_ones, "THIRD", &[], 1);
    hears.await.unwrap();
    assert_eq!(known(&laptop).await.1, [first]);
}

/// The laptop heard long ago who Bob is. The phone went on with his new
/// identity, and its note is here before its word. Hearing the old word once
/// more changes nothing, and after a removal it counts again.
#[async_test]
async fn test_a_word_from_before_stays_behind_a_note() {
    require_certificates();
    let (alice, bob) = (alice_herself().await, Person::new(bob()).await);
    let (laptop, new_bob) = (her_laptop(&alice).await, Person::new(bob.user()).await);
    for one in [&alice, &laptop] {
        show(&bob, &master_key(&bob).await, true, one).await;
    }
    let first = identity(&laptop, bob.user()).await.name().unwrap();
    let hears = async || {
        laptop.machine.know_as(bob.user(), &first, false, 1_000_000, false, &[], "OTHER", &[], 1).await.unwrap()
    };
    hears().await;
    for one in [&alice, &laptop] {
        show(&new_bob, &master_key(&new_bob).await, true, one).await;
        assert!(identity(one, bob.user()).await.identity_needs_user_approval());
    }
    let name = identity(&alice, bob.user()).await.name().unwrap();
    assert!(identity(&alice, bob.user()).await.pin_if_shown(&name, true).await.unwrap());
    let mut data = Data::new();
    exchange(&alice, &mut data).await;
    let is_changed = async || identity(&laptop, bob.user()).await.identity_needs_user_approval();
    for _ in 0..2 {
        exchange(&laptop, &mut data).await;
        assert!(!is_changed().await);
        assert_eq!(hears().await, KnownAs::KnownBetterHere);
        assert!(!is_changed().await);
    }

    laptop.machine.doubt_notes(MilliSecondsSinceUnixEpoch(ruma::uint!(1))).await.unwrap();
    assert!(is_changed().await);
    // With him the key comes back that was pinned before.
    show(&bob, &master_key(&bob).await, true, &laptop).await;
    assert!(!is_changed().await);
}
