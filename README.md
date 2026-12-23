# Nacre (working name)

Private chats and calls that a future quantum computer shouldn't be able to open. Every message,
file, reaction, call and backup is encrypted on the device, with keys that were agreed by X25519
**and** ML-KEM together. There is no older mode to fall back to.

> **Not ready for people who depend on it.** The encryption here is new, and nobody outside this
> project has reviewed it yet.

<p>
<img src="docs/evidence/interface/05-chat-desktop.webp" alt="A chat on a computer" width="68%">
<img src="docs/evidence/interface/05-chat-phone.webp" alt="The same chat in phone size" width="22%">
</p>

## What it does

Chats for two and for groups, photos, files, voice messages, replies, edits, reactions, search,
messages that disappear, several devices per account, checking a contact by emoji, encrypted
history backup, and voice and video calls with screen sharing. [The whole list](docs/FEATURES.md),
and [what was tested where](docs/TESTS.md).

## How it's built

| Part | From |
|---|---|
| Encryption library, `core/vodozemac` | Fork of vodozemac with a new Olm version: [design](docs/DESIGN.md) |
| Sync, rooms and storage, `core/matrix-rust-sdk` | Fork of matrix-rust-sdk with a post-quantum mode |
| Engine, interface and apps, `app/` | Written here |
| Servers | Synapse and LiveKit, both unmodified: [running them](docs/HOSTING.md) |

[Our own security review](docs/REVIEW.md) · [What we claim, and what we don't](docs/CLAIMS.md) · [Choices and reasons](docs/DECISIONS.md) ·
[Licences](docs/LICENSES.md) · [Before the first release](docs/RELEASE.md) · [Privacy](docs/PRIVACY.md) · [Report a weakness](SECURITY.md) · [Working on it](HANDOVER.md)
