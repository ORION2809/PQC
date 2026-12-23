# Before the first release

The code builds and passes its tests, see [TESTS.md](TESTS.md). What's left can't be done from here,
because it needs a person, a company or money. The order matters: the first three decide the rest.

| What | Why | Who |
|---|---|---|
| Outside review of the encryption | Olm version 3 is new. [DESIGN.md](DESIGN.md) and [REVIEW.md](REVIEW.md) are written for the reviewers | Owner picks and pays them |
| Name | "Nacre" is a working name and wasn't checked against trademarks. It is in `tauri.conf.json`, the icons and the interface | Owner |
| Servers | A domain, a machine for Synapse, one for LiveKit, backups: [HOSTING.md](HOSTING.md) | Owner |
| Developer accounts | Apple and Google ask for one, with their own terms | Owner |
| Signing keys | An Android upload key, an Apple certificate, a Windows certificate. Whoever has one can publish as you, so they belong in a safe place and never in this repository | Owner |
| Export rules | Apps with encryption need a notice in some countries, and both stores ask about it | Owner, with legal advice |
| Privacy policy and terms | Written from [PRIVACY.md](PRIVACY.md), with the operator's name | Owner |
| Push for iPhones | Apple's push is the only way to ring a closed iPhone. It needs the Apple account, a push gateway and an addition to the app that opens the message on the phone | After the account exists |
| A trial on real phones | An emulator has no real microphone, battery or mobile network. Two weeks with ten people finds the most | Owner with testers |
| Private reports of weaknesses | Turn on private vulnerability reporting in the repository's settings, see [SECURITY.md](../SECURITY.md) | Owner |

## Build the files

Start the workflow "Release build" by hand. It gives an unsigned Android app (`.aab` and `.apk`), and
installers for Windows and Linux. A Mac and an iPhone version need the Apple certificate:
`tauri ios build` and `tauri build` on a Mac, in `app/shell`.

## Claims

Before saying "first" anywhere, read [CLAIMS.md](CLAIMS.md) and search again.
