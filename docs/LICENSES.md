# Licence duties (from each project's own licence file)

| Part | Licence | Duty |
|---|---|---|
| matrix-rust-sdk, vodozemac | Apache-2.0 | Keep licence and notices; mark changed files |
| LiveKit server and Rust SDK | Apache-2.0 | Same, and pass on their NOTICE files |
| LiveKit's JavaScript client, React, Vite, Lucide icons, Tauri | Apache-2.0, MIT, ISC | Same |
| Schibsted Grotesk (the typeface) | OFL-1.1 | Keep its licence; not sold by itself |
| A few Rust crates (`imbl`, `cssparser` and others) | MPL-2.0 | Changes to those files would have to be published; we change none |
| libcrux-ml-kem | Apache-2.0 (confirm at the pinned version) | Same |
| Synapse | AGPL-3.0 or commercial | Run unmodified. If modified, users of the server must be offered the source |
| element-x-ios, element-x-android, element-call | AGPL-3.0 (element-call also commercial) | Reference only. No code, assets or text copied |
| Signal libsignal, SPQR, RingRTC | AGPL-3.0 | No code used. RingRTC was read to check a claim, not to build from |

`app/licences.py` lists every part that ships with its full licence text, fails on a licence it
doesn't know, and the app shows the list under Settings, Licences.

Not legal advice. Owner to have it checked before release.
