<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="docs/readme/hero-phone.webp">
    <img src="docs/readme/hero.webp" width="100%" alt="Nacre: chats and calls built to outlast quantum computers. Open source, on a server of your own. Beside it, a chat on a phone and a video call with four people.">
  </picture>
</p>

<h1 align="center">Nacre Chat</h1>

<p align="center"><b>Nacre Chat is an open-source messenger for post-quantum encrypted chats and calls between people, on a server of your own.</b><br>It isn't an AI chatbot or a plugin for one. <a href="https://orion2809.github.io/">Nacre Chat in short</a>.</p>

<p align="center">Chats, groups, files, voice and video calls, end-to-end encrypted and self-hosted: Matrix (Synapse) for chats, LiveKit for calls. Every message key comes from X25519 and ML-KEM together.<br>Free under Apache 2.0. Early work: no outside expert has reviewed it yet.</p>

<p align="center">
  <a href="LICENSE"><img alt="Licence: Apache 2.0" src="https://img.shields.io/badge/licence-Apache_2.0-0d5a5c?style=flat-square"></a>
  <a href="#what-isnt-ready"><img alt="Outside review: not yet" src="https://img.shields.io/badge/outside_review-not_yet-c2700c?style=flat-square"></a>
  <a href="docs/DESIGN.md"><img alt="Keys: X25519 and ML-KEM" src="https://img.shields.io/badge/keys-X25519_%2B_ML--KEM-0d5a5c?style=flat-square"></a>
  <a href="https://github.com/ORION2809/PQC/actions/workflows/server.yml"><img alt="Test of the whole server" src="https://img.shields.io/github/actions/workflow/status/ORION2809/PQC/server.yml?branch=main&style=flat-square&label=server%20test"></a>
  <a href="https://github.com/ORION2809/PQC/actions/workflows/android.yml"><img alt="Test on an Android emulator" src="https://img.shields.io/github/actions/workflow/status/ORION2809/PQC/android.yml?branch=main&style=flat-square&label=Android%20test"></a>
</p>

<p align="center">
  <a href="https://orion2809.github.io/PQC/"><b>Website</b></a> &nbsp;·&nbsp;
  <a href="https://www.instagram.com/building_nacre/"><b>Instagram</b></a> &nbsp;·&nbsp;
  <a href="https://www.youtube.com/@building_nacre"><b>YouTube</b></a> &nbsp;·&nbsp;
  <a href="#try-it-on-one-computer"><b>Try it</b></a> &nbsp;·&nbsp;
  <a href="#set-it-up-for-your-business"><b>Run it for your business</b></a> &nbsp;·&nbsp;
  <a href="#how-the-encryption-works"><b>How it works</b></a> &nbsp;·&nbsp;
  <a href="#what-was-tested"><b>What was tested</b></a> &nbsp;·&nbsp;
  <a href="docs/DESIGN.md"><b>Design</b></a>
</p>

> [!WARNING]
> **Don't rely on Nacre for anything sensitive yet.** Its encryption is new, and no outside expert has
> reviewed it. Try it, read it and try to break it, but keep what must stay secret somewhere else.

## What is Nacre Chat?

Nacre Chat, or Nacre for short, is a free, open-source, self-hosted messenger with post-quantum end-to-end encryption.
Some call that a quantum-safe or quantum-encrypted chat app. It has chats for two and groups, files, voice messages, and voice and
video calls. You host the server yourself: an ordinary Matrix server (Synapse), with LiveKit for the calls. It passes
on what people say without being able to read it.

At its heart is how the keys are made. Every message key comes from today's proven method, X25519, **and** from ML-KEM,
which is made to withstand quantum computers, both together. There is no older mode that the app could fall back to.
Signal and iMessage protect chats in a similar way. Nacre's point is to have chats and calls on a server of your own,
with code that anyone can check.

**[See the encryption in 3D, byte by byte, on the website](https://orion2809.github.io/PQC/)**. Short films about how it's
built are on [Instagram](https://www.instagram.com/building_nacre/) and
[YouTube](https://www.youtube.com/@building_nacre), both as building_nacre.

It's meant for teams and businesses that want their conversations on their own machine, and for people
who like to look inside. Nacre is the layer inside a shell, laid down one sheet at a time. It isn't connected
to [other things called Nacre](https://orion2809.github.io/PQC/about/#other-things-called-nacre), such as the learning app
for ChatGPT and Claude, the workspace nacre.ai, or Nacre Systems with its app Pearl.

### Who builds this?

Nacre Chat is built by Shreyas Suvarna, an AI and machine learning engineer from India. AI does a lot of the work: on the
code, the tests and the words. It's early, and no outside expert has reviewed it yet.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/readme/desktop-dark.webp">
    <img src="docs/readme/desktop-light.webp" width="88%" alt="Nacre on a computer: a list of chats on the left, and on the right a chat with a photo, an answer, a voice message and a reaction">
  </picture>
</p>

## Why "post-quantum"?

Most encrypted apps agree on a secret key with maths that ordinary computers can't undo. A large
quantum computer could. Nobody has one today, but someone can **record encrypted messages now and open
them years later**, once such a machine exists. For contracts, health or anything else that has to stay
private for a long time, that's a problem of today.

ML-KEM is a newer way to agree on a key, standardized by NIST in 2024 as
[FIPS 203](https://csrc.nist.gov/pubs/fips/203/final), and made to withstand quantum computers. Because it's
young, Nacre never uses it alone. It mixes it with X25519, which has protected chats for years. Someone would
have to break both.

## Questions people ask

| Question | Short answer |
|---|---|
| [Which chat apps are post-quantum today?](https://orion2809.github.io/PQC/post-quantum-messaging-apps/) | Signal and iMessage by default. WhatsApp began in December 2026. Eighteen apps compared, with sources |
| [What is a quantum-encrypted chat app?](https://orion2809.github.io/PQC/quantum-encrypted-chat-app/) | Nearly always one with post-quantum encryption: ordinary software, and nothing quantum in it |
| [Did AI break RSA encryption, and is my chat app affected?](https://orion2809.github.io/PQC/did-ai-break-rsa/) | Nobody has shown that for RSA as the internet uses it. In December 2026 two AI companies reported weaknesses in some cryptography, without saying which |
| [Is Matrix quantum-safe? Is Element?](https://orion2809.github.io/PQC/is-matrix-quantum-safe/) | Not yet. The Matrix team works on it as a priority |
| [Are group chats protected too?](https://orion2809.github.io/PQC/post-quantum-group-chats/) | In Signal and iMessage, yes. In most others not yet |
| [Which call apps have post-quantum encryption?](https://orion2809.github.io/PQC/quantum-safe-video-calls/) | Google Meet on the web, Zoom with a setting, Linphone with a setting |
| [How do post-quantum calls work?](https://orion2809.github.io/PQC/post-quantum-calls/) | The sound stays under AES. What changes is how the key gets from one device to the other |
| [Which open-source post-quantum messengers can I self-host?](https://orion2809.github.io/PQC/self-hosted-post-quantum-messenger/) | SimpleX for chats between two people. Nacre and several other young projects are being built, and a finished one for teams doesn't exist yet |
| [Can I host Signal myself, and what comes closest?](https://orion2809.github.io/PQC/self-hosted-signal-alternative/) | Hardly. SimpleX, Element, Snikket or Delta Chat instead, and what you'd give up with each |
| [Is Slack, Teams or Webex quantum-safe?](https://orion2809.github.io/PQC/post-quantum-team-chat/) | None of the big team chats says so for its chats. Twelve products compared, with questions to send to the maker |
| [What can my Matrix server read?](https://orion2809.github.io/PQC/check-what-your-matrix-server-can-read/) | Find out with one script that searches your own server for a word you made up |
| [What does it cost in bytes and time?](https://orion2809.github.io/PQC/post-quantum-encryption-cost/) | A few kilobytes where keys change, and less than a millisecond |
| [How do I add ML-KEM to a chat app?](https://orion2809.github.io/PQC/build-a-post-quantum-messenger/) | Mix ML-KEM with X25519, then find every other path that a message key takes |
| [What is Nacre Chat, and who builds it?](https://orion2809.github.io/PQC/about/) | A messenger for chats and calls between people, not an AI chatbot. All the facts on one page |

These were checked between 29 and 31 December 2026.

## What it does

| Part | What you get |
|---|---|
| **Chats** | For two and for groups: replies, edits, reactions, mentions, forwarding, drafts, and search that runs on your device |
| **Files** | Photos, videos, documents and voice messages, all encrypted before they leave |
| **Calls** | Voice and video, for two and for groups, with screen sharing. Tested with up to eight people |
| **Your control** | Messages that disappear, an app lock, and notifications that hide the text |
| **Trust** | Compare seven emoji to be sure who you're talking to. If someone's identity changes, nothing is sent to them until you accept it |
| **Devices** | Several devices on one account. A new one needs your recovery key or another device before it can read anything |
| **Looks** | Light and dark, phone and computer, larger text, and use by keyboard alone. [How it looks, and why](docs/LOOK.md) |

Each item with its state: [docs/FEATURES.md](docs/FEATURES.md).

<p align="center">
  <picture>
    <source media="(max-width: 600px) and (prefers-color-scheme: dark)" srcset="docs/readme/phones-narrow-dark.webp">
    <source media="(max-width: 600px)" srcset="docs/readme/phones-narrow-light.webp">
    <source media="(prefers-color-scheme: dark)" srcset="docs/readme/phones-dark.webp">
    <img src="docs/readme/phones-light.webp" width="100%" alt="Four phone screens: comparing emoji with a contact, a call ringing, a video call and a voice call">
  </picture>
</p>
<p align="center"><sub>Real pictures of the app in a window the size of a phone. The people on camera are drawn, and so is the boat.</sub></p>

## How the encryption works

```mermaid
sequenceDiagram
    autonumber
    participant A as Mira's phone
    participant S as Your server
    participant B as Tomás' phone
    B->>S: Public keys, signed with Ed25519 + ML-DSA-65: X25519 + ML-KEM-1024
    A->>S: Asks for Tomás' keys
    S-->>A: Passes them on
    Note over A: Checks both signatures and<br/>mixes both secrets into one key
    A->>S: Encrypted message
    S->>B: Passes it on, can't open it
    Note over B: Makes the same key and opens it
    B->>S: Answer, with a fresh X25519 + ML-KEM-768 exchange
    S->>A: Passes it on
```

- **Starting a chat.** Two devices agree on a key by X25519 and ML-KEM-1024 together. Each signature covers both halves, so the server can't take one away.
- **Every change of direction.** Whenever the other side answers, both keys are renewed, now with ML-KEM-768. A key that leaks once doesn't open what comes later.
- **Groups.** Messages use AES-256. Each sender's key goes to every approved device over the protected path above, and changes at least daily, after at most 100 messages, and when someone leaves.
- **Calls.** Sound and picture are encrypted on the device with 256-bit keys, which change when someone joins or leaves. The media server passes on data that it can't play.
- **No way back.** If a server hides, swaps or holds back keys, something may not get through, but it never goes out with a weaker lock.

People, their devices and the keys that start a chat are signed twice, with Ed25519 and ML-DSA-65 (FIPS 204), and both
must be right. Each message in a group, and each deletion, is still signed with Ed25519 alone: writing in another member's name would take the
group's key, control of the server and a way to break Ed25519. What contacts
with an older version of the app write may not arrive, and their chat says so. No outside expert has reviewed this yet.

The full story: [design](docs/DESIGN.md) · [decisions and reasons](docs/DECISIONS.md) · [what we claim, and what we don't](docs/CLAIMS.md)

## What the server can see

| The server can't read | The server can see |
|---|---|
| Messages, reactions, and which message someone answers | Who has an account, their name and picture |
| Photos, files and voice messages | Who is in which chat, and the chat's name and picture |
| Sound and picture of calls | Who writes to or calls whom, when, and how much |
| The keys, the recovery key, and the backup of the keys to your messages | IP addresses, device names, how far someone has read, and whom they blocked |

A server set up as below deletes messages and files after 30 days. The devices keep theirs until they're signed out, except for files that nobody opened in that time, if they're large (over 25 MB on a phone, 100 MB on a computer) or very many came at once. There is no
other copy, except the ones of the database that whoever runs the server keeps elsewhere, which hold locked messages: whoever loses their only phone loses what was older. More in [docs/PRIVACY.md](docs/PRIVACY.md).

## The parts

```mermaid
flowchart TB
    subgraph device["On each phone or computer"]
        ui["App and engine"] --- sdk["Our Matrix SDK"] --- crypto["Our vodozemac<br/>X25519 + ML‑KEM"]
    end
    subgraph server["Your server"]
        web["Caddy and nginx<br/>https with ML‑KEM"] --> synapse["Synapse<br/>accounts and chats"]
        web --> ticket["Ticket service<br/>opens calls"]
        web --> livekit["LiveKit<br/>passes calls on"]
        synapse --- db[("PostgreSQL")]
    end
    device -- "only encrypted content" --> server
    classDef part fill:#0d5a5c,stroke:#7ed0c5,color:#ffffff
    class ui,sdk,crypto,web,synapse,ticket,livekit,db part
    style device fill:#7ed0c522,stroke:#3c8c87
    style server fill:#7ed0c522,stroke:#3c8c87
```

| Folder | What's in it |
|---|---|
| [`core/vodozemac`](core/vodozemac) | The encryption library, with the new version 3 of its protocol |
| [`core/matrix-rust-sdk`](core/matrix-rust-sdk) | Sync, chats and storage, with a post-quantum mode |
| [`app/`](app) | Engine, interface, the apps for phones and computers, and the ticket service |
| [`hosting/`](hosting) | Everything that turns an empty machine into a server |
| [`tests/`](tests) | Tests that click through the whole app, with real servers and attacks |

Synapse and LiveKit run unmodified. Nacre speaks the [Matrix](https://matrix.org) protocol, but it can't chat
with ordinary Matrix apps, because they don't have this encryption.

## Try it on one computer

This runs the servers and the app on your own computer, and you talk to yourself in two browser windows.
Nothing goes to the internet. It was tried on Linux on 28 December 2026.

You need git, [Rust](https://rustup.rs) (tried with 1.97), Node.js 22, Python 3.12 or newer, a C compiler and
CMake, and about 7 GB of space.

**1. Get the code and build the app.** The second build takes about five minutes on four processor cores.

```sh
git clone --depth 1 https://github.com/ORION2809/PQC nacre
cd nacre
(cd app/ui && npm ci && npm run build)
(cd app && cargo build --locked -p nacre-bridge -p nacre-call-token)
```

**2. Get the two servers**, into a folder next to the code. On an Arm computer, write `arm64` in place of `amd64`.

```sh
python3 -m venv ../nacre-servers
../nacre-servers/bin/pip install matrix-synapse==1.167.1
curl -fsSL https://github.com/livekit/livekit/releases/download/v1.14.1/livekit_1.14.1_linux_amd64.tar.gz \
  | tar xz -C ../nacre-servers/bin livekit-server
```

**3. Start everything.**

```sh
PATH="$(cd ../nacre-servers/bin && pwd):$PATH" tests/servers.sh /tmp/nacre app/target/debug
```

**4. Open two windows** in Chrome or another Chromium browser:

- `http://127.0.0.1:4173/?profile=alice`
- `http://127.0.0.1:4173/?profile=bob`

In each, create an account on the server `http://127.0.0.1:8008`, with the usernames `alice` and `bob`. Then let
Alice start a chat with `@bob:pqc.localhost`, and call him.

To stop, run `kill $(cat /tmp/nacre/*.pid)`. Delete `/tmp/nacre` before you start again.

> [!NOTE]
> In a browser, the app keeps its secrets in plain files. That's for trying it out, never for real chats.
> If Synapse says `Couldn't listen on ::1`, your computer has IPv6 switched off for itself.

## Set it up for your business

Please wait for the outside review before real conversations go over it. To try it with your team:

### 1. A machine and two names

Any fresh Ubuntu 24.04 server with a public address will do, for example with 2 processors and 12 GB of memory,
which is what Oracle gives away for free. Point two names at it, one for chats and one for calls, such as
`chat.example.com` and `turn.example.com`: an A record each with the machine's address, no AAAA record that leads elsewhere, and
no proxy in front (at Cloudflare “DNS only”). Open these ports: **TCP 80, 443 and 7881, UDP 3478 and 7882**. You also need
**TCP 22** to log in to the machine with SSH. Most providers have it open already; if yours lets you, allow it only from your own address.

### 2. One file sets it up

Get [`hosting/oracle-setup.sh`](hosting/oracle-setup.sh) onto the machine. Despite its name it isn't only for
Oracle. Fill in the lines at the top, then run it as root:

```sh
curl -fsSLO https://raw.githubusercontent.com/ORION2809/PQC/deployment/hosting/oracle-setup.sh
nano oracle-setup.sh        # terms=yes  name=chat.example.com  turn=turn.example.com
sudo bash oracle-setup.sh
```

`terms=yes` says that you accept [the terms of Let's Encrypt](https://letsencrypt.org/repository/), who sign the
certificate. Choose the name with care: everyone's address ends with it, so it can't change later.

The script shows nothing where you started it. To see what it does, log in a second time:

```sh
sudo tail -f /var/log/nacre-setup.log
```

It's done when it says *Ready*. If it stands still right after the programs from Ubuntu, GitHub is still testing the newest
version, and it waits for that. If it says *Stopped*, it tries again every ten minutes until it works, so correct the
cause and wait: most often a port is still closed, or a name doesn't lead to the machine yet. If the connection broke
or the machine started again meanwhile, run the same command once more. And if you mistyped the name at the top, stop
the script with Ctrl+C, correct it, and run `sudo rm -f /etc/nacre/name /etc/nacre/turn-name` before you start it again.
That works until the log says *Ready*. After that, begin with a new machine.

Then open `https://chat.example.com`, with your name, on another device. It has to say that this is a Nacre server. If
nothing comes, port 443 is closed at your provider. Once two people are in, try a call between a phone on mobile data
and a computer: that needs the other ports.

### 3. Invite people

Accounts need an invite code, so strangers stay out:

```sh
sudo nacre-invite          # one person, one day
sudo nacre-invite 10 48    # one code for ten people, two days
```

Each command prints one code. The second one works ten times, so whoever has it can pass it on.

```sh
sudo nacre-person                  # shows who has an account
sudo nacre-person password NAME    # a new password for someone who forgot theirs
sudo nacre-person remove NAME      # closes the account of someone who has left
```

### 4. Connect phones and computers

There are no ready-made downloads yet. Fork this repository, turn on its Actions, open **Actions → Release build → Run
workflow**, and tick *desktop* if you want the files for Windows and Linux. GitHub builds them, and keeps them for a
day on the page of that run:

| For | What you get | What's still to do |
|---|---|---|
| Android | `arm64.apk` in `built-new`, unsigned. The one in `throwaway` is only for trying it out: it can never be updated | [Sign it](https://developer.android.com/tools/apksigner) with a key of your own, or Android won't install it |
| Windows | Installers, unsigned | Windows warns before it installs them |
| Linux | `.deb` and `.AppImage` | The `.AppImage` has to be allowed to run first: `chmod +x`, or its properties, *Permissions*. The `.deb`: `sudo apt install ./Nacre_*.deb`. There are no calls and voice messages on Linux |
| iPhone, Mac | No files yet | Both need a Mac and an Apple developer account |

In the app, everyone enters your server's name, for example `chat.example.com`, picks a username and a password,
and presses *Create account*. Then it asks for the invite code. The recovery key that it shows then opens the account on a new device when the old one is gone, so keep it safe.

### Good to know

- **Updates come from this repository.** Your server looks every two minutes for a new version on the branch `deployment`, and installs it once its tests have passed. So whoever maintains this project decides what runs on your server. To decide yourself, make a fork with its own `deployment` branch, turn its Actions on, and put its name in place of `ORION2809/PQC` in [`oracle-setup.sh`](hosting/oracle-setup.sh), [`nacre-update`](hosting/server/nacre-update) and [`server.yml`](.github/workflows/server.yml). The last two also hold this repository's number, `1508565800`: put your fork's there, which is the first `id` at `https://api.github.com/repos/YOU/YOUR-FORK`. Without it your server takes nothing. Do all of that before you set the server up: one that runs already goes on following the source that it was set up with. In `nacre-update`, leave the name inside `newest_app` as it is: from there your people hear of new versions of the app, on Android. On Windows and Linux you tell them yourself. If you sign the app with a key of your own, put your fork's name there too, and into `DOWNLOAD` and `RELEASES` in [`newest.ts`](app/ui/src/newest.ts), and publish your file there as `Nacre-android.apk`. Otherwise your people are offered an app that Android won't install over yours, and whoever removes yours for it loses their chats. **Nobody has tried that yet**, so try it before anyone uses the server.
- **What was tried.** GitHub runs this setup on a clean machine for every change, with a name made of its address. A name of your own hasn't been through that test.
- **Oracle's free server.** A workflow can make the whole machine for you: [docs/HOSTING.md](docs/HOSTING.md), which also has backups, settings and what a break-in would mean.

## What was tested

Every change to the app goes through the same long test: people sign up, chat, call, lose their connection, and meet a
server that tries to cheat. Afterwards the server's database is searched for anything they wrote. These are the runs of
28 December 2026.

| Where | Result |
|---|---|
| Whole server on a clean Arm machine | [39 of 39 steps](https://github.com/ORION2809/PQC/actions/runs/52232401963), and calls with only port 443 open |
| Android emulator, Android 15 | [42 of 42 steps](https://github.com/ORION2809/PQC/actions/runs/52232402116) |
| iPhone simulator, iOS 18 and iOS 26 | [40 of 40 steps](https://github.com/ORION2809/PQC/actions/runs/52232401941) on each. On an older Intel Mac, 38 of 40 |
| Linux app | [33 of 33 steps](docs/evidence/desktop/README.md) on 23 December, without calls |
| Encryption library | 224 tests, and a second implementation in Python that gets the same results |
| Damaged messages | More than 1.5 billion random inputs, no crash |

**Not tested yet:** real phones, a real mobile network, the app on Windows and Mac beyond building it, and calls
with more than eight people. Every item with its evidence: [docs/TESTS.md](docs/TESTS.md).

## What isn't ready

- **No outside review.** So far only our own, made by an AI model: [first](docs/REVIEW.md), [second](docs/REVIEW-2.md). The second lists what it found on 24 December 2026; its two points of medium weight have been fixed since.
- **No push on iPhones.** Messages and calls arrive only while the app is open. On Android they also arrive in the background, but not after it's swiped away or the phone was started again. A quiet notice says so then. With app lock on, nothing arrives once it has locked.
- **No downloads and no app stores.** You build the apps yourself, see above.
- **One library to update.** The Linux app uses a version of `zbus` with [a published weakness](https://rustsec.org/advisories/RUSTSEC-2026-0724). Phones and Windows don't use it.

What comes before a first release: [docs/RELEASE.md](docs/RELEASE.md).

## Help out

- **Found a weakness?** Please don't write about it in a public issue. [SECURITY.md](SECURITY.md) says how to report it privately and what counts.
- **Know cryptography?** Start with [the design](docs/DESIGN.md), sections 4 and 5. Whether that exchange holds is the question that matters most here.
- **Found a bug, or want to change something?** Open an [issue](https://github.com/ORION2809/PQC/issues) or a pull request. [HANDOVER.md](HANDOVER.md) shows where everything is and how to run the tests. What you send in comes under the same licence as the rest.

## Licence and thanks

Nacre is free under the [Apache License 2.0](LICENSE). You may use it, change it and build a business on it, as long as
you keep the licence and [the credits](NOTICE), and say what you changed. It comes without any warranty.

It stands on [vodozemac](https://github.com/matrix-org/vodozemac) and the
[Matrix Rust SDK](https://github.com/matrix-org/matrix-rust-sdk), [Synapse](https://github.com/element-hq/synapse),
[LiveKit](https://github.com/livekit/livekit), [libcrux](https://github.com/cryspen/libcrux) and
[Tauri](https://tauri.app). None of them made or endorsed Nacre. Synapse has a licence of its own, the AGPL: running it
as it is asks nothing of you, but if you change it, its users have a right to the code. [All licences](docs/LICENSES.md).
