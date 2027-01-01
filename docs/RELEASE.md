# Before the first release

The code builds and passes its tests, see [TESTS.md](TESTS.md). What's left can't be done from here,
because it needs a person, a company or money. The order matters: the first three decide the rest.

| What | Why | Who |
|---|---|---|
| Outside review of the encryption | Olm version 3 is new. [DESIGN.md](DESIGN.md) and [REVIEW.md](REVIEW.md) are written for the reviewers | Owner picks and pays them |
| Name | "Nacre" is a working name and wasn't checked against trademarks. It is in `tauri.conf.json`, the icons and the interface | Owner |
| Servers | A domain, a machine for Synapse, one for LiveKit, backups: [HOSTING.md](HOSTING.md) | Owner |
| Developer accounts | Apple and Google ask for one, with their own terms | Owner |
| Signing keys | The Android key (`hosting/make-android-key.sh`), an Apple certificate, a Windows certificate. Whoever has one can publish as you, so they belong in a safe place and never in this repository | Owner |
| Export rules | Apps with encryption need a notice in some countries, and both stores ask about it | Owner, with legal advice |
| Privacy policy and terms | Written from [PRIVACY.md](PRIVACY.md), with the operator's name | Owner |
| Push for iPhones | Apple's push is the only way to ring a closed iPhone. It needs the Apple account, a push gateway and an addition to the app that opens the message on the phone | After the account exists |
| A trial on real phones | An emulator has no real microphone, battery or mobile network. Two weeks with ten people finds the most | Owner with testers |
| Private reports of weaknesses | Turn on private vulnerability reporting in the repository's settings, see [SECURITY.md](../SECURITY.md) | Owner |

## Android: how a version gets out

People download the app from this repository's releases. This address always leads to the newest one:
<https://github.com/ORION2809/PQC/releases/latest/download/Nacre-android.apk>

The workflow [Release build](../.github/workflows/release.yml) does the work:

1. It takes a commit only when Checks, Server, Bugs and Android emulator passed for exactly that one.
2. It builds the app without any test code: one file for phones (arm64) and one for emulators.
3. It installs the finished file on emulators with Android 10 to 16 and uses it as a person would:
   account, recovery key, chat, video call, then the new version over the one that people have
   ([tests/ui/installed.mjs](../tests/ui/installed.mjs)).
4. It lets the version that people have and the new one talk to each other while days pass
   ([tests/ui/versions.mjs](../tests/ui/versions.mjs)).
5. It signs the app with the project's key. That job waits until the owner presses *Approve*.
6. It makes a **draft** of a release, which only the owner sees. *Publish release* puts it out.

Started by hand it only tries all this, with a key that it throws away, and no draft stays. A push to a
branch under `try-release/` does the same and mails nobody. For a real one take the tick away from *trial*.

**The first release.** The messages that carry the keys of a call have other fields than in the versions from before
January 2027, on purpose. So the server, the download page and all apps change on one day, and all devices of a person
together. Nobody signs out or installs anew meanwhile, and nobody starts an older version on the same device again: it
doesn't know the new lists, and writes over them. Start the workflow for this one without a version before, or step 4 waits for a
protected call between the two that can't come.

**Versions.** `0.2` stands in `tauri.conf.json`, `Cargo.toml` and `package.json`; the last number counts the
releases and is given at build time. `tests/ci/same_version.sh` says whether the places agree.

**By itself.** With the variable `RELEASES` in the repository's settings, the workflow
[Release when ready](../.github/workflows/release-when-ready.yml) looks every Monday whether the app has
changed since the last release and starts the newest commit that passed everything. `drafts` leaves the
publishing to the owner, `public` doesn't. Without the variable nothing happens by itself. A release waits up to 30 days
for *Approve*, and a later one waits behind it. A draft that was never published makes room for the next one.

**How people hear of it.** Only on Android: on Windows and Linux whoever hands out the files says it. Before the first
release the branch `deployment` has to hold a `nacre-update` with `newest_app` in it, or no server tells anybody. Each
server asks GitHub once an hour which release is the newest
(`nacre-update`) and says it at `/.well-known/nacre/app`. The app asks there twice a day. The server can
only name a number: the address of the download stands in the app, and Android refuses an update that's
signed with another key.

**The key.** `bash hosting/make-android-key.sh`, once, on the owner's Mac. It has to stay the same for as
long as the app exists: without it nobody can update, and whoever steals it can.

**Google's registration.** From January 2027 on, over several months and country by country, Android installs
an app from outside the Play Store only when its developer is registered with Google, or after the person has
switched on a setting for experienced users, which takes a day
([Google, 19 November 2026](https://developer.android.com/blog/posts/android-developer-verification-2027)). A free
account reaches up to 50 devices that agreed to it; the full one costs $25 once and asks for an ID.

## The other systems

"Release build" with *desktop* ticked gives unsigned installers for Windows and Linux. A Mac and an iPhone version
need the Apple certificate and a Mac. In `app/shell`, after `npm ci` in `app/ui`, with the next number in place of `0.2.N`:

```sh
python3 ../licences.py && (cd ../ui && npm run build)
../ui/node_modules/.bin/tauri build --target universal-apple-darwin --config '{"version":"0.2.N"}'
../ui/node_modules/.bin/tauri ios init --ci
../ui/node_modules/.bin/tauri ios build --config '{"version":"0.2.N"}'
```

Without the number every file is called 0.2.0, and a store takes each number once.

## Claims

Before saying "first" anywhere, read [CLAIMS.md](CLAIMS.md) and search again.
