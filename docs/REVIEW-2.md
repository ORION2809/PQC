# A second review, 24 December 2026

This is what stood open on that day. The two points of medium weight and several of the small ones have been fixed since.

Five separate passes over the whole code, each against what [DESIGN.md](DESIGN.md), [REVIEW.md](REVIEW.md)
and [DECISIONS.md](DECISIONS.md) promise: the vodozemac fork, the matrix-rust-sdk fork (both diffed
against their upstream commits from [UPSTREAM.md](../UPSTREAM.md)), the engine, the interface with its
shells, and the servers with the deployment chain. Made by an AI model, like the code and the review
before it; every finding below was checked against the exact lines. Nothing was run against real
servers or phones. It looked at the code as of commit 126d238 (the morning of 24 December); the two
commits after it, which delete messages after 30 days (`nacre-forget`, Synapse's `retention`), got only
a short look: parameters in every query, the synapse user over the local socket, nothing that stood out.
**It doesn't replace the outside review by a cryptographer that this project needs.**

**What holds.** The v3 key agreement and ratchet match the design: the ML-KEM secret goes into the key
derivation, ML-KEM public keys are validated, a one-time key goes only after the first message's MAC
passed, a new chain is taken only after its MAC passed, and nothing older than v3 can start or join a
session. The SDK asks only for hybrid keys, checks one signature over both halves, refuses classical
Olm, clamps the group key's life, sends only to devices their owner approved, and keeps the history
backup symmetric. The interface renders nothing as HTML, the policy allows no inline or outside
script, and the call's decrypting part drops frames that don't open. Nothing critical or high was found.

**Fix first.** The two medium findings, then the four marked ★ among the low ones: they are small
changes that close real gaps.

## Medium

| Where | What | What someone gets | Fix |
|---|---|---|---|
| `app/engine/src/disappearing.rs:100-117, 186-190` | "Delete for everyone", also the one a disappearing message does by itself, first deletes every event that calls itself an edit of the message, stops at the first refusal, and treats a refusal as done. The event cache lists edits from any sender. | Any ordinary member of a group sends an encrypted event that says it edits someone else's message. That person can't delete the stranger's event, so their own message is never deleted on the server: other devices only hide it, and anyone who later holds the key reads it. The room's creator has the power to delete others' events and isn't affected; every other member is. | Delete the message itself first; delete only edits whose sender is the message's sender; go on after a failed edit; count only the message's own refusal as final. |
| `hosting/server/settings.py:47-112` | Synapse answers `GET /_matrix/client/v3/profile/@someone:server` without a sign-in (`require_auth_for_profile_requests` is off by default), and Caddy passes all of `/_matrix/client/*`. No rate limit covers it. | Anyone on the internet learns the display name and picture address of every account whose name they guess, and whether an account exists at all, which feeds sign-in attempts. More than [PRIVACY.md](PRIVACY.md) says a stranger learns. | `require_auth_for_profile_requests: True` and `limit_profile_requests_to_users_who_share_rooms: True` in the homeserver settings. |

## Low

### Encryption library, `core/vodozemac`

| Where | What | What someone gets | Fix |
|---|---|---|---|
| ★ `core/vodozemac/Cargo.toml:70`, `src/types/mlkem.rs:89-178` | The fork calls libcrux's portable ML-KEM code only, as decided. But libcrux's build script compiles its NEON code into every Arm build and its AVX2 code into every x86-64 build unless `LIBCRUX_DISABLE_SIMD128` and `LIBCRUX_DISABLE_SIMD256` are set, and nothing in the repository sets them. | Nothing today. One future call to the non-portable entry point, or a dependency that makes it, would silently run the unverified code on phones, and no test would notice. The bug class is real: RUSTSEC-2025-0133 was a wrong ML-KEM secret in exactly that Arm code (the fork's libcrux 0.0.13 isn't affected). | Set both variables in `.cargo/config.toml` of `app` and `core/vodozemac` and in the workflows, so the code isn't even compiled. Say so in DECISIONS #4. |
| `docs/DESIGN.md:66, 89`; `src/olm/shared_secret.rs:40`; `src/olm/session/root_key.rs:91`; `contrib/check_olm_v3_vectors.py` | The code hashes `label || "_SETUP" || …` and `label || "_STEP" || …`; the design writes both without the suffix. The Python check says it follows the design, yet it has the suffixes. | Nothing: more separation is good. But someone implementing from the design wouldn't interoperate, and the "separate" check was written from the code. | Put the suffixes into §4 and §5 of the design. |
| `src/olm/hybrid_tests.rs` | Against §13 of the design: no test shows that the *ratchet step's* keys depend on the ML-KEM secret alone and on the X25519 secret alone (only the setup has one); the byte-flip tests are random samples of 256 over messages of 3 KB, and only for a message that starts a new chain; no one-way run crosses 40 or 2,000 messages in v3. | Weaker evidence than §13 claims, not a known bug. | A dependence test for `hybrid_kdf` like the setup's; flip every byte; one long one-way run; one flip test on a known chain. |

### Matrix encryption, `core/matrix-rust-sdk`

| Where | What | What someone gets | Fix |
|---|---|---|---|
| ★ `crates/matrix-sdk/src/encryption/backups/mod.rs:810-935, 458-520` | `maybe_enable_backups` and the two download functions don't call `refuse_if_post_quantum`. Opening the recovery key imports a classical backup key if the server's current backup is classical, stores it with the version, and reports the backup as enabled. | Dormant: the app never downloads from the classical backup, since its download strategy is "manual". One line in the app (`backup_download_strategy: AfterDecryptionFailure`) would start taking X25519-wrapped keys from it, which the design calls refused. | Refuse in all four functions, or skip the classical recovery key when importing secrets in post-quantum mode. |
| `crates/matrix-sdk/src/lib.rs:40-43`; `crates/matrix-sdk/src/authentication/oauth/mod.rs:225-226` | The compile-time guard against QR code with post-quantum covers the `qrcode` feature, which is QR *verification*. QR *sign-in* (MSC4108) is compiled in whenever encryption is, and the app simply doesn't call it. | A future call to `login_with_qr_code` would move the account's secrets through an X25519 channel, which the design says is off. | Compile the module out under post-quantum, or make its entry points return an error. |
| `crates/matrix-sdk/Cargo.toml:83-86` and the other two crates | Dehydrated devices (`unstable-msc3814`) have no compile-time guard against post-quantum; the app doesn't enable the feature. | Same kind of risk as above, by a build flag. | A `compile_error!` like the one for `qrcode`. |
| `crates/matrix-sdk/src/client/builder/mod.rs:181`; `crates/matrix-sdk-crypto/src/olm/account.rs:1977` | "Keys from before an invitation are never passed on" holds because `app/engine/src/account.rs:298` switches sharing history on invite off; the SDK's default is on. Outgoing room keys are still marked as shareable when the server says the room's history is `shared`. | A build that forgets the line, or an SDK consumer that doesn't know it, passes older keys to invitees. | Force it off under post-quantum in the client builder, and never mark keys as shareable. |
| `crates/matrix-sdk/src/encryption/symmetric_backup.rs:131-141, 253-263`; `app/engine/src/trust.rs:96-111` | A new recovery key re-encrypts the backup key under the new recovery key, but keeps the same backup key and the same backup version. Only "start over" makes a new backup key and deletes the old version. | Whoever saw the old recovery key and kept a copy of the old sealed backup key, which the server has, keeps opening the backup, including keys uploaded after the change. The design knows this and points to "Someone saw my recovery key"; the app offers that as "start over", meant for people who lost everything. | On a new recovery key, also make a new backup key, delete the old version, and upload again; or name the choice in the interface. |

### Engine, `app/engine`

| Where | What | What someone gets | Fix |
|---|---|---|---|
| ★ `src/calls.rs:376-384`; `.github/workflows/release.yml:29` | `NACRE_CALL_SERVICE` from the environment replaces the ticket service's address in every build. The release check looks only for `NACRE_TEST` and only in the Android app. | Anyone who can set the app's environment on a desktop, which an attacker on the machine already can, sends the sign-in proof and gets the call ticket, so they learn the identity and the call's times and addresses. Little, but DECISIONS #30 promises no such switch in a release. | `#[cfg(debug_assertions)]` around it; check every release file for `NACRE_`. |
| ★ `src/vault.rs:139-155`; `src/account.rs:96-103, 215-224`; `app/ui/src/screens/Settings.tsx:125, 230, 257` | The passcode is stretched with Argon2id and mixed with the device secret, which is right. But four characters are enough, nothing counts wrong tries, and the interface says "Without the passcode, nobody can open Nacre on this device". | On a desktop, anyone in the user's session reads the device secret from the keychain and the app folder, and tries all 10,000 four-digit codes offline in minutes. On an unlocked phone, automated tries take under an hour. | A counter in `vault.json` with growing delays; six digits or words as the minimum; softer words in the interface. |
| `src/account.rs:532-543, 134-144` | Every `M_UNKNOWN_TOKEN` that survives a token refresh wipes the device: session, database and search. The `soft_logout` flag, which the protocol has for exactly this case, is ignored. Changing the password sends no `logout_devices: false`, so the protocol's default signs out, and so wipes, every other own device. | A hostile server answers two requests with that error and a device loses every key it holds and whatever wasn't in the backup yet. Harmless twin: change your password on the phone and the laptop loses its chats. | On `soft_logout`, lock and ask for the password again instead of wiping; pass `logout_devices: false`; upload the backup before any wipe. |
| `src/timeline.rs:631-650, 840-901`; SDK `room/mod.rs:858-897` | A reply names the quoted message by its ID inside the ciphertext, which is good. The quoted message is then fetched by ID, and the answer isn't checked to have that ID. | The server can show a different real message, from its real sender, in place of the one that was answered. It can't forge words or senders. | Compute the fetched event's reference hash and compare it with the ID; otherwise mark the quote as unchecked. |
| `src/calls.rs:366-405, 73-75` | The ticket's `url` and `token` from the homeserver's ticket service go to the interface as they are, and the media server learns `user|device` in clear. | A hostile homeserver points calls at its own media server and learns participants' addresses, user and device IDs and timing; a `ws://` address sends the signalling in clear. Content stays closed: keys are per device, in v3 messages. | Accept `wss://` only; consider a pseudonym per call; say in §11 of the design that the media server learns the chat address and device. |
| `src/trust.rs:291`; `app/Cargo.toml:12-13` | The words "X25519 with ML-KEM-1024, then ML-KEM-768 at every turn" are a constant. The post-quantum feature is on only through two dependency lines, and nothing in the engine fails to build without it. | A build from a changed manifest, or a dependency clean-up, runs as a classical Olm v1 app and still shows the words. | A `post-quantum` feature on the engine that is required, with `compile_error!` without it; or read the algorithm from the account at start. |

### Interface and shells, `app/ui`, `app/shell`

| Where | What | What someone gets | Fix |
|---|---|---|---|
| `app/ui/src/call.ts:75-92` | The part that tells livekit's worker "every track is encrypted" covers the `decode` and `setEncrypted` messages. When Chromium reuses a receiver for a new track, livekit-client 2.26.3 sends `updateCodec` with the server's `encrypted` flag instead, and that message isn't patched. | A hostile media server marks a track as unencrypted on that path and the worker passes its bytes on undecrypted. The interface still plays only tracks it believes encrypted and matched to a member, so nothing was shown or heard; but the invariant DECISIONS #31 states isn't true on that path, and one gate is left. | Also set `encrypted: true` on `updateCodec` messages that aren't for encoding. |
| `app/ui/src/media.ts:103-128`; `screens/Details.tsx:46-51`; `screens/Settings.tsx:100-104` | Photos are redrawn to drop what the camera wrote, but a picture the web view can't decode (HEIC on Android, for one), every video, and a profile picture that failed to re-encode go out as they are, with no word. | A place and a device name leave with a picture the user believed cleaned; a profile picture reaches the server in clear with them. | Refuse or warn when decoding fails; warn for videos; require a successful re-encode for profile pictures. |
| `app/shell/mobile/android/MainActivity.kt`; iOS shell | No `FLAG_SECURE` on Android: the recents screen keeps a picture of the chat on disk, and other apps can record the screen. No cover view on iOS when the app goes to the background. | Chat content in the app switcher and in screen recordings, also after the lock engaged. | Set the flag, perhaps behind a setting; a cover view on iOS. |
| `app/ui/src/parts/Message.tsx:228`; `screens/Conversation.tsx:232`; `media.ts:11-27` | A picture without a thumbnail is downloaded and decrypted in full as soon as it is shown; every message of the view is rendered; the cache counts files, not bytes; the size shown comes from the sender. | A member sends dozens of 50 MB "pictures" without thumbnails and the recipients' app runs out of memory. | Fetch above a size only on request; a cache bound in bytes; load as items come into view. |

### Servers and deployment, `hosting`, `app/call-token`, `.github/workflows`

| Where | What | What someone gets | Fix |
|---|---|---|---|
| `app/call-token/src/main.rs:63-108`; `app/engine/src/calls.rs:898-906` | A ticket is for any signed-in user and any media room name. The name is a hash of room and a random call name, so outsiders can't guess it. Someone who was in the chat during the call knows it. | A member removed from a chat during a call keeps fetching tickets for the rest of that call and sees who stays and for how long. They open no media: keys change on leave. The server could always do this. | Start a new media room when membership shrinks during a call, as the app does for a rebuilt connection; or say so in §7 of the design. |
| `app/call-token/src/main.rs:159-163`; `hosting/server/Caddyfile:68-70` | Nothing limits how often the ticket endpoint may be asked. Each request makes Synapse look a token up. | A flood ties up Synapse's database connections; a signed-in user mints unlimited tickets. | A per-address limit in the service or in Caddy. |
| All workflows; `hosting/server/nacre-update` | Actions are taken by tag (`actions/checkout@v4`), which their owners can move. The Oracle workflow now pins the two actions that run beside the cloud key and keeps that key away from any token that can write. In the other workflows no secret is at stake. A token that can push to `deployment` could set it back to an older commit that once passed, and the server would install that older version. | A moved tag in the gate workflow could make a bad commit pass, not change what the server installs. Going back to an old passed version is the real power of a push right, which DECISIONS #49 accepts; branch protection can take it from tokens. | Pin all actions to commits; protect `deployment` against force pushes. |
| `hosting/server/settings.py:47-112` | No password policy (Synapse's default allows one character) and sessions never run out. | "123456" falls at one try every six seconds within hours once the account's name is known (see the medium finding). The new device gets no keys, but reads all the server knows and can remove the user's devices. | `password_config.policy` with a minimum of 12; refresh tokens when the client asks for them. |
| `hosting/server/units/*.service` | The units have the first tier of sandboxing (no new privileges, read-only system, no capabilities, private tmp and devices). They lack `RestrictAddressFamilies`, `SystemCallFilter=@system-service`, `ProtectKernel*`, `RestrictNamespaces`, `LockPersonality` and the like. | A code execution in Synapse, LiveKit or Caddy gets a shell with the whole system call surface. | Add them; the Server workflow already prints `systemd-analyze security`. |

## Notes

- `app/shell/Cargo.toml:17-19`, `src/driver.rs`: the test driver is compiled out by a feature and lets whoever answers on its socket run anything in a test build. Nothing stops `tauri build --features test-driver`; only the Android release is checked for it. A `compile_error!` for the feature in a release build closes that.
- `core/matrix-rust-sdk/crates/matrix-sdk-crypto/src/machine/mod.rs:1293-1298`: v3 decryptions are labelled `OlmV1Curve25519AesSha2`, so nothing downstream can tell v3 from v1.
- `app/engine/src/account.rs:395-423`: a server that hides the user's identity key at sign-in gets the app to make a new identity without asking. Contacts see the change, so it isn't silent, but the client does the attacker's work.
- `app/engine/src/rooms.rs:619-635`: the disappearing time is a room setting the server can write, not only read; a device then deletes its own messages on the server's schedule.
- `app/engine/src/timeline.rs:619-629`: the timeline path remembers an expiry from an unencrypted event, unlike `disappearing.rs:126-139`.
- `app/engine/src/vault.rs:234-243`: `vault.json` is written without `fsync`; a crash at that moment leaves an empty file, and every local database is lost (the recovery key and backup bring the messages back).
- `app/engine/src/calls.rs:862`: `created + STALE_AFTER` on a time any member writes can overflow; a debug build panics, a release build skips the entry. `saturating_add`.
- `app/engine/src/timeline.rs:288-304`: `media.get` returns a whole file as base64 in one value; a server can serve any size.
- `app/ui/src/parts/Message.tsx:214-250`, `system.ts:8`: file names are shown as sent; a right-to-left override makes `invoice‮fdp.exe` read as `invoiceexe.pdf`. The app never opens saved files itself.
- `hosting/oracle-setup.sh:33-40`: the first start runs `nacre-update` from the tip of `deployment` before the "Server passed" gate; only what it installs is gated. Same circle of people, a precision for HOSTING.md.
- `hosting/server/settings.py:106-107`, PRIVACY.md: "addresses are forgotten after a week" is wider than `user_ips_max_age` does: the last address of each device stays with the device. `delete_stale_devices_after` would also stop sending keys to dead devices.
- `hosting/server/nacre-backup`, `nacre-update:93-95`: Synapse keeps access tokens in clear, so a database copy lets its holder act as every user until the tokens are removed. HOSTING.md's break-in section should say: delete all `access_tokens` rows and make new `macaroon-secret` and `form-secret`.
- `hosting/server/nginx.conf:25-32`: the TURN path on 443 allows TLS 1.2 with Ubuntu's OpenSSL. Inside are TURN messages and media that is already encrypted end to end, so a recording yields only what the design concedes for DTLS. `TLSv1.3` alone works with the browsers' WebRTC.
- `hosting/server/nacre-network`: only IPv4 rules; nginx and TURN listen on IPv6 too. At Oracle there is no IPv6 address, so nothing is reachable; on another machine the script should also set `ip6tables` and a default deny.
- journald keeps LiveKit's identities and Synapse's user IDs without a time limit; `MaxRetentionSec=14day`.
- `hosting/server/install.sh:96`: `cargo build --locked`, so a lockfile mismatch fails loudly.
- `app/shell/src/lib.rs:70-72`: `NACRE_LOG` raises log levels in a release; `tauri.conf.json:15`: the release policy still lists the test addresses.
- `docs/REVIEW.md`: "libcrux's expanded ML-KEM keys aren't wiped from memory" is out of date; libcrux 0.0.13 zeroizes its private keys and randomness. Dead stack copies of the 64-byte seed remain, as in any safe Rust.

## Not confirmed, worth a test

- Whether Chromium web views reach the `updateCodec` path in this app's flows (camera off and on, people coming and going): log the worker's messages in the Android emulator run.
- A HEIC picture on the Android emulator: look at the uploaded bytes for a place.
- Twenty pictures of 40 MB without thumbnails on a real phone.
- That Synapse deletes the backup's rows on `DELETE /room_keys/version/{v}`.
- reqwest 0.13's `tls_certs_only` on Android: replaces the roots or adds to them.
- Oracle's IAM policy in HOSTING.md was not tried; `manage compartments in tenancy` is wider than needed.

## Checked and found sound

Key derivations of §4 and §5 to the byte, MAC before any state change, one-time key removed after the MAC, canonical encoding enforced, constant-time MAC check, zeroization of seeds and secrets, encrypted pickles with the new fields, decoders without panics and with a fuzz target; hybrid-only key claims, signature over both halves, `algorithms` inside the signed device keys, Megolm clamps, identity-based sharing with pin violations blocking, gossip only among own verified devices, the symmetric backup's nonce, associated data and padding, encrypted relations and ignored clear ones; the engine's trust rules on both sending and receiving, the vault's keys and lock, accounts and sign-out, per-device call keys bound to the authenticated sender, room creation settings, TLS without a bypass, a closed command surface; no HTML rendering, blob types restricted, downloads through native dialogs, a strict content policy, no inline or outside script, AES-GCM-256 for frames with failed frames dropped and nothing published before encryption is on, notifications without text by default, device secrets in the keychain or Keystore and out of backups; and on the server, only the client API, media, the ticket and LiveKit's RTC path reachable, TLS 1.3 with ML-KEM first, registration by token only, no federation, authenticated media, the ticket's grants limited to join, publish and subscribe, LiveKit bound to localhost, the update chain's checks and rollback, downloads by checksum and installs by hash, secrets made on the machine with tight permissions, and the Oracle workflow's key kept from any token that can write.
