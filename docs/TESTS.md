# How Nacre Chat is tested: every feature, its test and the evidence

Made-up people sign up, chat, send files and call each other on real servers, also on one that cheats. Afterwards the
server's database and files are searched for everything they wrote. You can run
[a search like that on your own Matrix server](https://orion2809.github.io/PQC/check-what-your-matrix-server-can-read/) too.

One line for every item in [FEATURES.md](FEATURES.md): what is done, where it runs, and where the
evidence of the last run is kept. "Interface test" is [`tests/ui/e2e.mjs`](../tests/ui/e2e.mjs): the
real interface and engine for up to four people and a second device, against a real Synapse and
LiveKit. Its last run is in [evidence/interface](evidence/interface/README.md).

**Where these ran:** Linux, two app sizes (390×844 and 1280×820) in Chromium. That is not a phone
and not an emulator. The Android emulator and iPhone simulator runs are listed at the end.

| Item | What the test does | Runs in | State |
|---|---|---|---|
| P1 | 210 library tests; an independent Python version agrees byte for byte | vodozemac | passed |
| P2 | 557 crypto tests in post-quantum mode, 483 in the ordinary one | matrix-sdk-crypto | passed |
| P3 | A proxy withholds, strips or swaps keys, lists no devices, shows no certificates, or answers with errors. The app says "Not sent", nothing leaves it, and only version 3 goes to devices | Interface test | passed |
| P3 | A server that also has someone's Ed25519 and X25519 keys, but not their ML-DSA keys: false, foreign and missing certificates, added devices, swapped one-time keys, sessions, notes and pictures. Nothing goes to it, and nobody looks compared who isn't | `tests/live/forger.rs`, 9 tests | passed |
| P4 | Search of the server's database and files for everything the tests wrote | [result](evidence/interface/server-is-blind.txt) | passed |
| P5 | Keys change on join and leave; someone removed gets none; a listener on the media server receives data but no picture; the media server can't speak under anyone's name; no forged quote; nothing goes to a third person in a chat for two | Interface test, `tests/live.rs`, [listener](evidence/interface/outsider.json), [forged media](evidence/interface/forged-media.json) | passed |
| P6 | A second device reads old messages with the recovery key | Interface test | passed |
| P7 | The protection screen follows app lock and connection | Interface test | passed |
| A1 | Create, sign out, sign in, change password, delete | Interface test | passed |
| A2 | Key shown, checked, refused when wrong, used on a second device; new keys after someone saw it | Interface test | passed |
| A3 | Rename and remove a device; the removed one clears itself | Interface test | passed |
| A4 | Seven emoji match on both sides, then "Verified" | Interface test, `tests/live.rs` | passed |
| A5 | A changed identity stops sending until accepted | Interface test, matrix-sdk-crypto tests | passed |
| A6 | Lock hides all, wrong passcode refused, right one opens | Interface test, vault test | passed |
| C1 | Last message, unread, pin, mute, archive, search | Interface test | passed |
| C2 | Chat, group, accept, decline, leave, block, unblock | Interface test | passed |
| C3 | Delivery marks; a message written without a connection goes out later | Interface test | passed |
| C4 | Reply, edit, delete, react, copy, mention, forward | Interface test | passed |
| C5 | Typing, read marks, 70 messages back to the first, in order | Interface test | passed |
| C6 | Photo with caption, video, file, voice message | Interface test | passed |
| C7 | Name, picture, roles, invitation, removal | Interface test | passed |
| C7 | 60 people in one group: everyone reads every message, also after someone leaves | `tests/live.rs`, `a_group_of_many` | passed |
| C8 | Search on the device, and jump to the message | Interface test | passed |
| C9 | A message goes for everyone after its time | Interface test | passed |
| C10 | A draft survives a reload | Interface test | passed |
| V1 | Ring, answer, decline, caller gives up | Interface test | passed |
| V2 | Three people, grid and speaker view | Interface test | passed |
| V2 | Eight people in one video call: everyone sees and hears everyone, also after someone leaves | `tests/ui/bigcall.mjs`, [picture](evidence/big-call.webp) | passed |
| V3 | Mute, camera, another microphone, screen sharing | Interface test | passed |
| V4 | The media server freezes and comes back | Interface test | passed |
| V4 | A call key gets lost on the way: the call says that it's missing, asks again and goes on | Interface test | passed |
| U1 | Pictures in both sizes, light and dark | Interface test | passed |
| U2 | Keyboard only; reduced motion; the back button closes what lies on top; axe finds nothing on any screen of the run (contrast, names, order) | Interface test | passed; a screen reader run by a person still open |
| U3 | Empty, offline and error states | Interface test | passed |
| U4 | A notification hides the text unless allowed | Interface test | passed |
| U5 | Android and iPhone builds | GitHub's machines | Android, Windows and Linux build, unsigned; the iPhone app builds for the simulator, a version for real phones needs the Apple account |
| U6 | The licence list is complete and shown | Interface test, `app/licences.py` | passed |

## In the real app

| Where | State |
|---|---|
| Desktop app on Linux | 33 of 33 steps passed, also closing and reopening the app, [evidence](evidence/desktop/README.md). Calls and voice messages are left out: the web view there has neither |
| Android emulator | 42 of 42 steps passed: calls, also with another app in front, messages in the background, attacks, back button, keyboard, closing and reopening, [evidence](evidence/android/README.md) |
| iPhone simulator, iOS 26 | 40 of 40 steps passed, calls and attacks included, [evidence](evidence/iphone-26/README.md) |
| iPhone simulator, iOS 18 | 40 of 40 steps passed on 28 December, [the run at GitHub](https://github.com/ORION2809/PQC/actions/runs/52232401941). On an Intel Mac 38 of 40, open |

## The parts by themselves

`.github/workflows/checks.yml` runs these on every push.

| What | Result, 23 December 2026 |
|---|---|
| matrix-sdk-crypto, post-quantum mode | 476 passed, 1 left out by its authors |
| matrix-sdk-crypto, original mode | 479 passed, 1 left out by its authors |
| vodozemac fork, all features | 210 and 14 passed |
| matrix-sdk-crypto, -base, matrix-sdk and matrix-sdk-ui together, original mode | 2,619 passed, 3 left out by their authors |
| matrix-sdk-base, matrix-sdk and matrix-sdk-ui, post-quantum mode | 1,379 passed. 51 don't fit this mode: they expect what it refuses, which is unencrypted reactions, edits, polls and places, Curve25519 backups, and ordinary one-time keys |
| Known weaknesses in the libraries (RustSec list and npm), 24 December | none. Nine of the app's libraries are listed as no longer maintained, without a known weakness: they come with Tauri, the key store library and the SDK. `checks.yml` looks again on every push |
| Test vectors, computed again by a second implementation in Python | all equal |
| Random input to the v3 message decoder (AFL++) | More than 1.5 billion inputs in two hours on two cores, no crash, no hang. Repeat for days before release |
