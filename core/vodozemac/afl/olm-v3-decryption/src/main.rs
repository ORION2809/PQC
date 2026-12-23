//! Damaged version 3 messages, for a session that exists and for a new one.
//!
//! `olm-v3-decryption --seed <folder>` writes two real messages to start from.

use afl::fuzz;
use vodozemac::olm::{Account, OlmMessage, SessionConfig};

fn main() {
    let alice = Account::new();
    let mut bob = Account::new();
    bob.generate_one_time_keys(1);
    let key = bob.hybrid_one_time_keys().into_values().next().unwrap();
    bob.mark_keys_as_published();
    let mut session = alice.create_outbound_hybrid_session(bob.curve25519_key(), &key).unwrap();
    let first = session.encrypt("first").unwrap();
    let OlmMessage::PreKey(pre_key) = &first else { unreachable!() };
    let mut bobs = bob
        .create_inbound_session(SessionConfig::version_3(), alice.curve25519_key(), pre_key)
        .unwrap()
        .session;

    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--seed") {
        let folder = args.next().expect("a folder");
        let reply = bobs.encrypt("reply").unwrap();
        for (name, message) in [("first", &first), ("reply", &reply)] {
            let (kind, bytes) = message.to_parts();
            std::fs::write(format!("{folder}/{name}"), [&[kind as u8], &*bytes].concat()).unwrap();
        }
        return;
    }

    fuzz!(|data: &[u8]| {
        let Some((kind, bytes)) = data.split_first() else { return };
        let Ok(message) = OlmMessage::from_parts((*kind & 1).into(), bytes) else { return };
        // Under AFL, vodozemac skips the check of the MAC, so that damage gets
        // past it and deeper into the code. Some messages then "open". What
        // counts here is that nothing panics. That a changed byte never opens is
        // a test in src/olm/hybrid_tests.rs.
        let _ = session.decrypt(&message);
        let _ = bobs.decrypt(&message);
        if let OlmMessage::PreKey(message) = &message {
            let _ = bob.create_inbound_session(SessionConfig::version_3(), message.identity_key(), message);
        }
    });
}
