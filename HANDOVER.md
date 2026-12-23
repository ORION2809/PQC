# Handover (23 December 2026)

Done: upstream sources fetched and pinned (UPSTREAM.md), read, and the design, claims and licence
notes written in docs/. Nothing has been compiled and no upstream test has been run.

Waiting: the owner's yes to install the packages the upstream projects list, on the cloud
computer only. Asked in the main chat; not answered when this was written.

Next, once they say yes:
1. Build and test vodozemac, then matrix-sdk-crypto, at the pinned commits. Record results.
2. Bring up Synapse and LiveKit locally (docker is installed, its service was not running).
3. Fork vodozemac: add v3 as docs/DESIGN.md sections 4 and 5 set out, tests from section 13.

Where the change goes in vodozemac: src/olm/shared_secret.rs (setup), account/one_time_keys.rs and
fallback_keys.rs (paired KEM keys), session/root_key.rs, ratchet.rs and double_ratchet.rs (ratchet),
messages/*.rs (wire format), session_config.rs (version 3).
In matrix-sdk-crypto: types/one_time_keys.rs, types/mod.rs (algorithm name), olm/account.rs,
session_manager/sessions.rs, gossiping/machine.rs, types/events/room/encrypted.rs. The key-claim and
key-count code names signed_curve25519 directly.

Known limits: dl.google.com is reported refused here (Android SDK). iPhone builds need a Mac.
LiveKit's Rust SDK downloads a prebuilt WebRTC from its GitHub releases; not tried yet.
