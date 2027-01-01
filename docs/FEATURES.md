# What Nacre Chat can do: every feature and its state

Chats for two and for groups, files, voice messages, voice and video calls, several devices, and recovery with a key. What
people say and send is end-to-end encrypted with post-quantum keys. What isn't ready is on the list as well. The project in short:
[What is Nacre Chat?](https://orion2809.github.io/PQC/about/)

Each item is done only when its test has passed against the local Synapse and LiveKit servers.
What each test does and its evidence: [TESTS.md](TESTS.md).
Status: `[ ]` open, `[~]` partly, `[x]` test passed. Working name of the app: Nacre.

## Protection
- [x] P1 Hybrid session setup and ratchet. *Done when* vodozemac's tests pass and the Python check agrees.
- [x] P2 The Matrix SDK starts, publishes and accepts version 3 only. *Done when* its tests pass with
  the feature on, and with it off nothing changed.
- [x] P3 No downgrade by the server. *Done when* a proxy that strips, swaps or withholds keys leads to
  no message sent, never to a classical message.
- [x] P4 The server stores only ciphertext. *Done when* a search of Synapse's database and media after
  the test chat finds no test text, file content or key, and every encrypted to-device message is version 3.
- [x] P5 Call media keys travel in version 3 messages and rotate on join and leave. *Done when* a
  client without the key gets no usable media and a leaver's key stops working.
- [x] P6 Encrypted history backup with a symmetric key. *Done when* a fresh device with the recovery
  key reads old messages, and the server copy has no classical key wrap.
- [x] P7 A protection screen that says what is and isn't protected, from live state and not fixed text.

## Account and devices
- [x] A1 Create account, sign in, sign out, change password, delete account.
- [x] A2 Recovery key shown once, checked, and usable on a new device.
- [x] A3 Device list, rename, remove, and new-device warning.
- [x] A4 Verify own device or a contact by comparing emoji.
- [~] A5 A contact's changed identity stops sending until accepted.
- [x] A6 App lock.

## Chats
- [x] C1 Chat list with last message, unread count, pin, mute, archive and search.
- [~] C2 Start a one-to-one chat or a group; accept or decline invites; leave; block.
- [x] C3 Send text with delivery state, retry and offline queue.
- [x] C4 Reply, edit, delete, react, forward, copy, mention.
- [~] C5 Typing, read receipts, date and unread markers, loading older messages.
- [x] C6 Photos, videos, files and voice messages, encrypted, with previews made on the device.
- [~] C7 Group name, photo, members, roles, invites and removal.
- [x] C8 Search inside messages, on the device only.
- [x] C9 Disappearing messages.
- [x] C10 Drafts are kept per chat.

## Calls
- [x] V1 One-to-one voice and video with ringing, answer, decline and missed call.
- [x] V2 Group calls with grid and speaker view.
- [~] V3 Mute, camera switch, device choice, screen share.
- [x] V4 Reconnects after a network drop.

## App
- [x] U1 Original interface, light and dark, phone and desktop sizes.
- [~] U2 Works by keyboard and screen reader; respects reduced motion and text size.
- [x] U3 Clear empty, loading, offline and error states.
- [x] U4 Notifications on the device that hide content if asked.
- [ ] U5 Android and iPhone builds from one code base.
- [x] U6 Licence notices inside the app.

## Needs hosting or accounts, so after the owner sets those up
- Push when the app is closed (needs a push gateway, Apple and Google accounts).
- Store listings, signing keys, encryption export forms.
- Outside security review.

## Known limits
- On Android, messages and calls arrive while the app is open or in the background. With app lock on, nothing arrives once it has locked. Swiped away from the list of recent apps it's closed, and nothing arrives until it's opened again.
- On an iPhone they arrive only while the app is open. Anything else needs Apple's push service, and an account with Apple.
- On Windows and Linux, closing the window closes the app, and nothing arrives until it's opened again. On a Mac the app goes on without its window, unless app lock is on: then it locks, and nothing arrives.
- On macOS 13 the system can pause the app some minutes after its window was closed or hidden. From macOS 14 on it doesn't.
- On Windows, a click on a notification opens its chat while it’s on the screen. Once it has moved to the list of notifications there, a click only opens the app, or does nothing.
- The Linux desktop app has no calls and no voice messages, because the web view there has neither.
- A group can have up to 400 people. The biggest one tested has 60 people, all running on one computer: a message reached the last of them after 2 seconds, the very first after 6. The biggest call has eight, everyone with a camera. Bigger groups cost more with every device, see [DESIGN.md](DESIGN.md), section 10.

Left out on purpose: link previews and stickers from servers (they tell a server what is in the
chat), phone-number lookup (needs a contact server), chatting with ordinary Matrix apps.
