# Feature list

Each item is done only when its test has passed against the local Synapse and LiveKit servers.
Status: `[ ]` open, `[~]` partly, `[x]` test passed. Working name of the app: Nacre.

## Protection
- [x] P1 Hybrid session setup and ratchet. *Done when* vodozemac's tests pass and the Python check agrees.
- [x] P2 The Matrix SDK starts, publishes and accepts version 3 only. *Done when* its tests pass with
  the feature on, and with it off nothing changed.
- [ ] P3 No downgrade by the server. *Done when* a proxy that strips, swaps or withholds keys leads to
  no message sent, never to a classical one.
- [x] P4 The server stores only ciphertext. *Done when* a search of Synapse's database and media after
  the test chat finds no test text, file content or key, and every encrypted to-device message is version 3.
- [ ] P5 Call media keys travel in version 3 messages and rotate on join and leave. *Done when* a
  client without the key gets no usable media and a leaver's key stops working.
- [x] P6 Encrypted history backup with a symmetric key. *Done when* a fresh device with the recovery
  key reads old messages, and the server copy has no classical key wrap.
- [ ] P7 A protection screen that says what is and isn't protected, from live state and not fixed text.

## Account and devices
- [ ] A1 Create account, sign in, sign out, change password, delete account.
- [~] A2 Recovery key shown once, checked, and usable on a new device.
- [ ] A3 Device list, rename, remove, and new-device warning.
- [~] A4 Verify own device or a contact by comparing emoji.
- [~] A5 A contact's changed identity stops sending until accepted.
- [ ] A6 App lock.

## Chats
- [ ] C1 Chat list with last message, unread count, pin, mute, archive and search.
- [ ] C2 Start a one-to-one chat or a group; accept or decline invites; leave; block.
- [ ] C3 Send text with delivery state, retry and offline queue.
- [ ] C4 Reply, edit, delete, react, forward, copy, mention.
- [ ] C5 Typing, read receipts, date and unread markers, loading older messages.
- [ ] C6 Photos, videos, files and voice messages, encrypted, with previews made on the device.
- [ ] C7 Group name, photo, members, roles, invites and removal.
- [ ] C8 Search inside messages, on the device only.
- [ ] C9 Disappearing messages.
- [ ] C10 Drafts are kept per chat.

## Calls
- [ ] V1 One-to-one voice and video with ringing, answer, decline and missed call.
- [ ] V2 Group calls with grid and speaker view.
- [ ] V3 Mute, camera switch, device choice, screen share.
- [ ] V4 Reconnects after a network drop.

## App
- [ ] U1 Original interface, light and dark, phone and desktop sizes.
- [ ] U2 Works by keyboard and screen reader; respects reduced motion and text size.
- [ ] U3 Clear empty, loading, offline and error states.
- [ ] U4 Notifications on the device that hide content if asked.
- [ ] U5 Android and iPhone builds from one code base.
- [ ] U6 Licence notices inside the app.

## Needs hosting or accounts, so after the owner sets those up
- Push when the app is closed (needs a push gateway, Apple and Google accounts).
- Store listings, signing keys, encryption export forms.
- Outside security review.

Left out on purpose: link previews and stickers from servers (they tell a server what is in the
chat), phone-number lookup (needs a contact server), chatting with ordinary Matrix apps.
