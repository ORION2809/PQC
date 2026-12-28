# Licences and what they ask for

Nacre itself is under the [Apache License 2.0](../LICENSE): everything in this repository that isn't
marked otherwise. [NOTICE](../NOTICE) has the credits, and [UPSTREAM.md](../UPSTREAM.md) lists each file
that was changed in the two forks. Anyone who passes the app or its code on has to pass on both files,
and mark what they changed. Nothing in this repository is under another licence than Apache 2.0. The parts it's built
with, or runs next to, keep their own, from each project's own licence file:

| Part | Licence | Duty |
|---|---|---|
| matrix-rust-sdk, vodozemac: changed copies in `core/` | Apache-2.0 | Keep licence and notices; mark changed files. Done as lists in UPSTREAM.md; the changed files don't carry a line of their own yet |
| LiveKit server, run unmodified | Apache-2.0 | None while it only runs. Whoever passes it on includes its licence and NOTICE |
| LiveKit's JavaScript client, React, Vite, Lucide icons, Tauri | Apache-2.0, MIT, ISC | Pass on their licence texts and notices with the app, see below |
| Schibsted Grotesk (the typeface) | OFL-1.1 | Keep its licence; not sold by itself |
| Instrument Serif (the typeface) | OFL-1.1 | Keep its licence; not sold by itself |
| A few Rust crates (`imbl`, `cssparser` and others) | MPL-2.0 | Changes to those files would have to be published; we change none |
| libcrux-ml-kem 0.0.13 and libcrux-ml-dsa 0.0.13 | Apache-2.0 | Same |
| Synapse, not part of this repository | AGPL-3.0 or commercial | Run unmodified. If modified, users of the server must be offered the source |
| element-x-ios, element-x-android, element-call | AGPL-3.0 (element-call also commercial) | Reference only. No code, assets or text copied |
| Signal libsignal, SPQR, RingRTC | AGPL-3.0 | No code used. RingRTC was read to check a claim, not to build from |

`app/licences.py` lists every part that ships with its full licence text, fails on a licence it
doesn't know, and the app shows the list under Settings, Licences.

Not legal advice. Owner to have it checked before release.
