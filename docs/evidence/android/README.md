# The last full run with the app on an Android emulator

2026-12-24 04:06 UTC, 42 of 42 steps passed, commit 5e163c1.
[The run at GitHub](https://github.com/ORION2809/PQC/actions/runs/51502205596) has the full log, and the pictures as a download.

One person used the Android app (a test build) on an emulator with Android 15 and its web view (Chrome 124).
The others used the interface in Chromium (Electron) on Linux. In step V1 V3 P5 another app came to the front during
the call, and Android left the microphone on.
An emulator is not a real phone: battery, real microphones and mobile networks aren't covered.

Five of the six runs before this one passed in full. In the other one a call key got lost in the group call, and the
app didn't ask for it again. Now it does, and a step of its own loses a key on purpose. Earlier runs were cut short by
the emulator itself: it crashed in SwiftShader, the software that draws its screen, until Mesa took its place.
The server was a local Synapse and LiveKit. Afterwards nothing that the people wrote could be read on it.

| Items | Step |
|---|---|
| A1 A2 U1 | Two people create accounts and prove they kept their recovery key |
| U3 | Empty states say what to do |
| C2 C3 C5 | A chat starts, the invitation is accepted, and the first message is there |
| C4 | Reply, react, edit, delete, copy |
| U2 U5 | The back button closes what lies on top, then the chat |
| U5 | On Android the bars and the keyboard cover nothing, and back leaves the app open |
| C6 | Photo with caption, video, file and voice message |
| C1 C8 C10 | Search on the device, drafts, pin, mute, archive, mark as unread |
| U5 P7 | Closed and opened again, the app still has the account, the keys and the chats |
| U4 U5 | Messages and calls reach an Android phone while another app is open |
| A4 | Comparing emoji verifies the contact on both sides |
| V1 V3 P5 | A voice call rings, is answered, becomes a video call and ends |
| P5 FORGE | Someone in the media room without a key receives the call but can’t open the picture |
| V1 | A call can be declined, and a call nobody answers is over when the caller leaves |
| A1 | A third person joins |
| U1 | Dark theme and text size |
| C2 C7 | A group: name, two invitations, roles, a new name |
| C4 | Mention and forward |
| V2 P5 | A group call with three people, in grid and speaker view |
| V3 | Sharing the screen |
| V4 | A call survives a media server that stops answering for a while |
| U4 | Notifications hide what was written, unless they’re allowed to show it |
| C7 P5 | Someone removed from the group gets nothing that is written later |
| C9 | Disappearing messages go for everyone |
| A6 | App lock hides everything and opens with the passcode |
| P7 U6 | The protection screen follows the live state, and the licences are there |
| A2 P6 | A second device is approved with the recovery key and reads the history |
| A3 | The device list renames and removes a device |
| C2 | Blocking hides someone and can be undone |
| C3 U3 | Without a connection messages wait, and go out when it’s back |
| P3 | A server that withholds, strips or swaps keys gets no classical message out of the app |
| P5 C4 | A server can’t put its own words into a quote |
| V4 P5 | A call key that got lost on the way is asked for again |
| P5 C2 | Someone whom the server slips into a chat for two is seen, and gets nothing |
| A5 A2 | Someone starts over without a recovery key: nothing goes to them until they’re accepted |
| A2 A5 SEEN | Someone saw the recovery key: new keys, the old one opens nothing, the history stays |
| C2 C5 C7 | Decline an invitation, load a long history, a group picture, leave a group |
| U2 | Reduced motion is respected |
| U2 | The keyboard alone opens a chat, writes and leaves |
| A1 | Change the password, sign out, sign in with it, delete the account |
| U2 | Every screen above can be read with weak eyes and with a screen reader (axe) |
| U3 | Nothing went wrong in the background |
