# The last full run of the interface test

2026-12-23 19:22 UTC, 38 of 38 steps passed. Two app sizes in Chromium (Electron) on Linux, with a local Synapse and LiveKit.
It is **not** a run on a phone or in an emulator.

| Items | Step | Seconds |
|---|---|---|
| A1 A2 U1 | Two people create accounts and prove they kept their recovery key | 6 |
| U3 | Empty states say what to do | 0 |
| C2 C3 C5 | A chat starts, the invitation is accepted, and the first message is there | 3.3 |
| C4 | Reply, react, edit, delete, copy | 3.3 |
| U2 U5 | The back button closes what lies on top, then the chat | 0.4 |
| C6 | Photo with caption, video, file and voice message | 5.5 |
| C1 C8 C10 | Search on the device, drafts, pin, mute, archive, mark as unread | 4.9 |
| A4 | Comparing emoji verifies the contact on both sides | 1.8 |
| V1 V3 P5 | A voice call rings, is answered, becomes a video call and ends | 11.3 |
| P5 | Someone in the media room without a key receives the call but can’t open the picture | 31.6 |
| V1 | A call can be declined, and a call nobody answers is over when the caller leaves | 7.3 |
| A1 | A third person joins | 2.2 |
| U1 | Dark theme and text size | 1 |
| C2 C7 | A group: name, two invitations, roles, a new name | 5.1 |
| C4 | Mention and forward | 0.9 |
| V2 P5 | A group call with three people, in grid and speaker view | 14.2 |
| V3 | Sharing the screen | 5.5 |
| V4 | A call survives a media server that stops answering for a while | 36.5 |
| U4 | Notifications hide what was written, unless they’re allowed to show it | 1.2 |
| C7 P5 | Someone removed from the group gets nothing that is written later | 2.5 |
| C9 | Disappearing messages go for everyone | 31.1 |
| A6 | App lock hides everything and opens with the passcode | 2.7 |
| P7 U6 | The protection screen follows the live state, and the licences are there | 1.2 |
| A2 P6 | A second device is approved with the recovery key and reads the history | 3.1 |
| A3 | The device list renames and removes a device | 2 |
| C2 | Blocking hides someone and can be undone | 3.1 |
| C3 U3 | Without a connection messages wait, and go out when it’s back | 6.8 |
| P3 | A server that withholds, strips or swaps keys gets no classical message out of the app | 26 |
| P5 C4 | A server can’t put its own words into a quote | 15.9 |
| P5 C2 | Someone whom the server slips into a chat for two is seen, and gets nothing | 2.4 |
| A5 A2 | Someone starts over without a recovery key: nothing goes to them until they’re accepted | 9.8 |
| A2 A5 | Someone saw the recovery key: new keys, the old one opens nothing, the history stays | 9.3 |
| C2 C5 C7 | Decline an invitation, load a long history, a group picture, leave a group | 14.2 |
| U2 | Reduced motion is respected | 0 |
| U2 | The keyboard alone opens a chat, writes and leaves | 0.9 |
| A1 | Change the password, sign out, sign in with it, delete the account | 5.5 |
| U2 | Every screen above can be read with weak eyes and with a screen reader (axe) | 0 |
| U3 | Nothing went wrong in the background | 0 |

Pictures: [01-start-desktop](01-start-desktop.webp), [01-start-phone](01-start-phone.webp), [02-invite](02-invite.webp), [03-menu](03-menu.webp), [04-send-photo](04-send-photo.webp), [05-chat-desktop](05-chat-desktop.webp), [05-chat-phone](05-chat-phone.webp), [06-search](06-search.webp), [07-verify-desktop](07-verify-desktop.webp), [07-verify-phone](07-verify-phone.webp), [08-contact](08-contact.webp), [09-calling](09-calling.webp), [09-ringing](09-ringing.webp), [10-voice-call](10-voice-call.webp), [11-outsider](11-outsider.webp), [11-video-desktop](11-video-desktop.webp), [11-video-phone](11-video-phone.webp), [12-call-small](12-call-small.webp), [13-appearance-dark](13-appearance-dark.webp), [14-group-details](14-group-details.webp), [15-group-call-desktop](15-group-call-desktop.webp), [15-group-call-phone](15-group-call-phone.webp), [16-speaker-view](16-speaker-view.webp), [17-reconnecting](17-reconnecting.webp), [17-screen](17-screen.webp), [18-disappearing-dark](18-disappearing-dark.webp), [19-locked](19-locked.webp), [20-protection](20-protection.webp), [21-settings](21-settings.webp), [22-approve](22-approve.webp), [23-devices](23-devices.webp), [24-offline](24-offline.webp), [25-nobody](25-nobody.webp), [25-outage-sender](25-outage-sender.webp), [25-outage](25-outage.webp), [25-strip](25-strip.webp), [25-swap-sender](25-swap-sender.webp), [25-swap](25-swap.webp), [25-withhold-sender](25-withhold-sender.webp), [25-withhold](25-withhold.webp), [26-identity-changed](26-identity-changed.webp), [27-forged-quote](27-forged-quote.webp), [28-third-person](28-third-person.webp)
