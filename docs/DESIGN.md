# Post-quantum chat and calls on Matrix: encryption design

This is the full encryption design of Nacre Chat, an open-source messenger. In short: it keeps Matrix's Megolm for
messages and changes Olm, which carries the keys. Each session starts with X25519 and ML-KEM-1024 together and renews its
keys with X25519 and ML-KEM-768 together. The keys for groups, files and calls travel only through these sessions.
Easier to read, with pictures: [what it takes to make Matrix post-quantum](https://orion2809.github.io/PQC/post-quantum-matrix/),
[the ratchet, byte by byte](https://orion2809.github.io/PQC/post-quantum-double-ratchet/) and
[how calls are sealed](https://orion2809.github.io/PQC/post-quantum-calls/).

Status: 29 December 2026. Implemented as described and tested, see [TESTS.md](TESTS.md). **No outside
cryptographer has reviewed it. It must not protect real people until that review is done.**

## 1. Goal and limits

Someone who records all traffic today, and later owns a quantum computer, must not be able
to read messages, files or calls ("harvest now, decrypt later"). An attacker must break both
X25519 and ML-KEM to read content.

Someone who can already break Ed25519 *while people are chatting* must not be able to pass for one of
them. Since 29 December 2026, people, their devices and the keys that start a session are signed with
Ed25519 and ML-DSA-65 together, and both signatures must be right (section 8a).

Not covered:
- What is still signed with Ed25519 alone: each message in a group (section 8) and each deletion
  (section 8b). Whoever breaks Ed25519 also needs the group's key and control of the server to write in
  someone's name, and control of the server to delete.
- Contacts and devices from before the certificates. They count with Ed25519 alone until they have
  one (section 8a).
- A compromised phone, a malicious app build, traffic analysis.
- Hiding metadata from the server (section 11).

## 2. Attackers considered

| Attacker | Answer |
|---|---|
| Passive recorder, quantum later | Hybrid key agreement everywhere a content key travels |
| Malicious homeserver or LiveKit server | Sees ciphertext; signed keys; no silent downgrade; can still block or delay, or sign a device out, which then deletes its chats |
| Network attacker | TLS outside, end-to-end encryption inside |
| Key theft at one moment | Forward secrecy, and healing at each change of direction, both hybrid |
| Active quantum attacker at setup | Has to break ML-DSA-65 as well as Ed25519. Not covered for contacts and devices from before the certificates, see section 1 |

## 3. What carries secrets, and what happens to it

This is the core list. One missed classical path loses the whole promise, because message
keys that leak later open everything they protected.

| Path in matrix-rust-sdk today | Quantum-safe? | Decision |
|---|---|---|
| Olm session setup (3DH, X25519) | No | Replace: section 4 |
| Olm double ratchet (X25519) | No | Replace: section 5 |
| Megolm message encryption (AES-256, HMAC-SHA-256) | Yes, symmetric | Keep |
| Megolm key sharing, key requests, forwarded keys, secret sharing | Travels in Olm | Safe once Olm is v3 |
| **Server key backup** (`m.megolm_backup.v1.curve25519-aes-sha2`) | **No.** The server holds every message key wrapped to an X25519 key | **Refused.** Replaced by a symmetric backup: section 6a |
| Secret storage (recovery key) | Symmetric | Keep, for cross-signing keys only |
| **Sign-in by QR code** (X25519 channel that carries account secrets) | **No** | **Off in v1** |
| Emoji verification (X25519) | Authenticates, carries no content key | Keep the exchange, and have the emoji depend on all keys: section 8a |
| Encrypted files | AES-256 key inside the message | Keep |
| Reactions, and which message something answers | Ordinary Matrix sends both in the clear | Encrypted like messages; unencrypted ones are ignored |
| Shared room history bundles | Key travels in Olm | Off: keys from before an invitation are never passed on (section 6) |
| Dehydrated devices | Symmetric at rest, but its published keys are classical | Off in v1 |
| Call media keys | Travel in Olm | Section 7 |
| Local database | Symmetric | Keep |

## 4. Session setup

It follows the shape of Signal's PQXDH (revision 3, public domain) on Olm's existing 3DH.

Bob publishes one-time keys and a fallback key. Each is one signed object:

    "<alg>:<id>": { "key": X25519 public (EB), "kem_key": ML-KEM-1024 public (KB),
                    "fallback"?: true, "signatures": Ed25519 and ML-DSA-65 }

Each signature covers both halves, so a server cannot pair halves from different keys or drop
the KEM half. From a device without a certificate the app takes a key with the Ed25519 signature alone.
For older apps a copy of the fallback key stands under their name for it, signed that way (section 8a).

Alice checks the signatures, validates KB as FIPS 203 requires, makes an ephemeral EA, and
computes `(ct, ss) = ML-KEM-1024.Encaps(KB)`.

    DH1 = DH(IA, EB)   DH2 = DH(EA, IB)   DH3 = DH(EA, EB)
    T   = SHA-256(label || "_SETUP" || IA || IB || EA || EB || KB || ct)
    R0 || C0 = HKDF-SHA-256(salt = 0^32,
                            ikm  = 0xFF^32 || DH1 || DH2 || DH3 || ss,
                            info = label || "_ROOT" || T, 64 bytes)

- The label names protocol, version, curve, hash and KEM. All fields are fixed length.
- Hashing the whole transcript is stricter than PQXDH asks. ML-KEM already binds KB into ss;
  binding ct and identities as well costs nothing.
- The first message carries IA, EA, EB and ct. EB selects Bob's stored pair, both halves.
- ML-KEM decapsulation never reports an error. A tampered ct gives a different ss, and the
  first message's MAC fails. Bob deletes the one-time pair only after that MAC passes, as
  vodozemac does now.
- Private KEM keys are stored as 64-byte seeds.
- As in Olm, a first message built on a fallback key can be replayed; the SDK's replay check
  and weekly fallback rotation stay.

## 5. Ratchet

Every change of direction mixes a new X25519 exchange and a new ML-KEM-768 exchange.

    Party starting chain i, holding the peer's T(i-1), K(i-1):
      new X25519 pair T(i);  new ML-KEM-768 pair K(i)
      (ct(i), ss(i)) = Encaps(K(i-1))
      H(i) = SHA-256(label || "_STEP" || T(i-1) || T(i) || K(i-1) || ct(i) || K(i))
      R(i) || C(i) = HKDF-SHA-256(salt = R(i-1),
                                  ikm  = DH(T(i), T(i-1)) || ss(i),
                                  info = label || "_RATCHET" || H(i), 64 bytes)

Alice's first chain comes from setup, so it carries T(0), K(0) and no ct.

Every message in a chain repeats T(i), K(i), ct(i), as Olm already repeats its ratchet key.
Any one message is then enough, so loss and reordering behave as in Olm. The MAC covers the
header. A new chain is accepted, and state changed, only after the MAC passes.

**Why this ratchet.** A KEM in the double ratchet's public step is the construction analysed by
Alwen, Coretti and Dodis (2018/1037), whose abstraction accepts any KEM. Apple's PQ3 uses
the same parameter split, Kyber-1024 at setup and Kyber-768 for rekeying, but rekeys about
every 50 messages to save bytes. Signal's Triple Ratchet with ML-KEM Braid spreads the bytes
out; its specification is public domain but its code is AGPL, and it is far more complex. Olm
carries keys and not chat text, so messages are few and bytes matter less. We choose the
simple form and pay in size.

**What is not proven.** The hybrid combination and transcript binding above are standard moves,
but this exact protocol has no published proof. That is the first question for the reviewer.

**Messages.** AES-256-CBC with HMAC-SHA-256, all 32 MAC bytes (Olm v1 keeps only 8). Chain keys
come from labels that only v3 uses; from there on, message keys are derived as in Olm.

**One-way sessions** never heal, as in Olm. Open item: open a new session after a set age.

## 6. Groups

Megolm stays. It is symmetric, and its session key reaches each device through a v3 session.
It rotates every 100 messages or every day, and when someone leaves or a device is removed.
The room's own setting comes from the server and can only make that shorter.
Within one Megolm session there is no healing; rotation is what limits a leaked key.
The Ed25519 key that signs group messages is classical and needed only at receipt.
The device from which somebody removes a member asks the server who is left before it sends anything more.

People see messages from their invitation on, so whoever is invited gets keys before accepting. With an app of their own
making they can read along without ever saying yes, and stand in the list of people as “Invited” meanwhile.
Only devices that a known identity has approved get keys, and only those of people who belong in the chat (6c).
A chat for two in which someone else turns up is
shown with everyone in it, and nothing is sent to it. With whom a chat for two is, a device writes down when
something is first sent there, and goes by that from then on, not by the server's list. Keys from before an invitation are never
passed on. A quoted message is held to the same rules as the message itself.

## 6a. History backup

One random 32-byte key per account, made on the device and kept in secret storage, which the
recovery key opens. Making a new recovery key removes what the old one opened and makes a new backup
key: everything on the device that another one could still need is uploaded again, and then the old
backup is deleted. The user's other
approved devices get the new key in an encrypted message. So does a device that was approved with pictures
and not with the recovery key: otherwise it couldn't open anything from before. One that its owner was
asked about and hasn't confirmed, after another one was removed, gets nothing. A server that kept an old copy could still
use a stolen old key on it to be a device of the user, so "Someone saw my recovery key" also makes a
new identity. The user's devices also begin new message keys in every chat then, because those in use are in the old backup. The
other people go on with theirs for up to a day or a hundred messages: with the old key and a copy of the old backup,
what they write until then can still be read. Each Megolm key is sealed with XChaCha20-Poly1305, a fresh 24-byte nonce, and
room and session as associated data, after padding to a multiple of 512
bytes. The server can't add keys, because it can't make a valid box. What the device knew about
the key's sender is inside, so an imported key doesn't look better checked than it was.

A recovery key that opens nothing can be mistyped, or the server shows something else than what belongs to it. The key itself
says which: it carries a sign that no slip in typing leaves right but by chance. If it's whole, the app never calls it wrong, and says whom to
ask before starting over, because a server that wants the old messages and everybody's trust gone would only have to hide what the key opens.
A key that opens an older state of the account, because the server kept that, isn't noticed.

Whoever approves a device of their own with somebody's password and recovery key, or with their open
phone, reads what comes from then on, and what the server still has from before. So every device writes down which approved devices it has seen, by
name and key, and an hour after a new one it asks its owner about it. The server has no say in that, nor has
the clock of the device, which whoever holds it can set.

The server deletes messages after 30 days ([PRIVACY.md](PRIVACY.md)), and the app is built for that. The
device keeps every message in its own encrypted store. When it was away for longer, it shows what it
had, then what the server still has, without an error in between. It fetches files when their message
gets onto the device, as news or with older history, not when someone opens them. A new device fetches the older messages of every chat by itself. Very large files, and more than enough in one day, wait until
someone opens them, so that nobody can fill a device. The app says so next to them. A new device gets only what the server still has, and the app
says so when it makes and shows the recovery key. There is no other backup: a lost phone takes the
older history with it. The owner chose that, so that a break-in at the server has little to find.

A new device hears from the others what no server may tell it: who was removed or blocked, who compared pictures, which chats are
gone. It asks after two minutes, four times, and then once a day for a month. If nothing has come after ten minutes, it says so, because a
server that lets nothing through between them looks the same as a phone in a drawer. Until then it asks its owner a little more. If the
server shows none of the others when the device comes, there's nobody to ask, and nothing is said.

What was said to a device while it was away for longer is gone from the server as well, also that somebody
deleted a message or that its owner deleted a chat on another device. So a device that was away for longer than the
server keeps messages, or for more than seven days, asks the user's other devices, encrypted (`io.github.orion2809.known_ask`, with the
time since when), and only those that it tells things itself. They answer only an approved device of the
same user that isn't still being asked about (8), with what a new device gets (`io.github.orion2809.known`) and, since then: the
chats that the user deleted, and the deletions of messages with the signature of whoever deleted them (8b). Without that
signature none counts here, so nobody's words are taken away in their name. Each device remembers for 400 days which
chats were deleted. If the user has no other device, or none of them heard of it either, the messages stay, and the note in the
chat says that some may have been changed or deleted since.

Whether others see what the user has read is one choice for all of the user's devices. They tell each other,
and the latest choice counts.

## 6b. Messages that disappear

The time is inside each encrypted message. When it's over, every device takes the message, its edits
and its files off itself, by the time that it wrote down when the message came. It counts from when the message was sent: from the
later one of what the server says and what stands inside the encryption. With an older time from the server
it would go before anybody has read it, and its sender's own devices would sign its deletion. A server that keeps
deletions back can't bring anything back. If the server's clock says that it isn't over yet, or the
device hasn't heard from the server since its own clock was set, the message is only hidden. That lasts a day, and the app has to have run for an hour in one go. A clock that is wrong for a moment would empty it for good otherwise. The same goes if the server's clock went on by hours since the message came, or right before that (712). And if that clock is set
back, the message goes all the same, two days after its end at the latest, by the time that the server told last. Whoever sets it back again each day can still put that off. The
sender's device also deletes the message for everyone. Nobody else's does: whoever wrote it would see when
that device is online, and could ask for it with a message that the app doesn't even show. If the sender's device
stays away, the server drops the sealed text with everything else from that day. The setting itself is a room
setting that the server can read and write, so a message gets the time that its sender saw above the
text box when they sent it. Synapse keeps the ciphertext of deleted events for a day, and
files until their 30 days are over, both without any key. Someone can always take a picture of a screen.

One key of a group session opens up to a hundred messages, so it stays on the devices and in the backup when
one of them goes. It goes two days after the last of them did, by the server's clock, and only when the
chat is on the device from its first message to its newest: a device that lacks a part of it can't say
what the key still opens. What the app itself says with the same key, for example that somebody has another name, and
reactions keep it for 33 days at most. Until then, whoever kept the sealed messages from the server and later gets
hold of a device with its passcode, or of the recovery key, can open what those keys open, also messages
that are deleted or have disappeared. When someone deletes a whole chat, its keys go at once, from all
their devices and from the backup.

If the server says for how many days it keeps messages, a key also leaves the backup three days after the
newest message that it opens was deleted there, though never in the first 33 days, and isn't put into
a later one either. It stays on the devices, with the
messages. No new device could get these messages any more, so the key would only help whoever kept the sealed ones and
later finds the recovery key. Without that the backup of somebody who writes a lot would also grow by a hundred
thousand keys a year, and a new phone would have to fetch all of them at once.

## 6c. Who belongs in a group

In Matrix the server says who is in a room. It could write that Ann invited Eve and that Eve joined, and
everyone's app would hand Eve the keys of what comes next, with nothing but a line in the chat about it.
So whoever lets somebody in signs that:

```text
type:      "io.github.orion2809.people", state key: the user who says it
words:     { "people": { user: [how often they were let in, how often they went,
                                when they were let in last, in milliseconds since 1970,
                                the fingerprint of their identity (8a), base64] } }     as text
signature: base64(0x01 || master ML-DSA key || self-signing ML-DSA key || identity: both signatures
                  || words: both signatures)
signed:    M("words about a room"; user, hash of the identity statement (8a), room, words)
```

What a user writes into their own account for their other devices has one more part, `heard`: a list of people with
the keys they had, and for each of `people` in order which of those they're known by, as in `,,0,0.2`. Whoever has none
there is known without anybody's word. The user's other devices take nothing from a note without it. If one of those
turns out to be somebody else, whoever is there only by their word is out again.

The identity part is the one of a certificate (8a), so whoever knows the person's identity can check the words
without having seen the device that signed them, also years later. An identity that changed and wasn't looked at doesn't count.
The server takes 64 KB of it, which is enough for the 400 people that a group can have. Everyone passes on what the others say,
but nothing about people who were never seen in the group: a member could make up so many that no one's words would fit.

Each device keeps a book of who belongs in each group:

- Whoever makes a group believes themselves. Whoever accepts an invitation believes the person it came from.
  Nobody signs an invitation, so that holds only for a group of which the device knows nothing yet. In one that it
  knows, the person belongs there by the word of the others, like everybody else.
- From there on, everyone whom somebody in the book let in goes into the book, whatever the order is.
- Whoever leaves or is taken out is out. Letting them in again counts one higher, so the words from
  before don't bring them back. The news that they left counts if it's from after the time in `at`, as both
  can reach a device in any order. Who is out is taken only from the person whose invitation was
  accepted, from admins, and from one's own devices. Otherwise any member could shut out all others.
- Nobody lets themselves in, and a time in `at` that lies ahead counts as now. A member could otherwise make
  sure in advance that they, or somebody they help, stay in the book after they were taken out.
- Whoever is named without a fingerprint isn't believed to be in, and nobody says it of others: an address alone is
  only what the server showed. Such a person counts as nobody's until somebody who knows them says so.
- Whoever went can have said a moment before whom they let in, and that counts, for those who were in the group or invited
  when this device heard that they went. Who that was is settled once. It brings in nobody who comes later, and is looked for
  a day at most.
- Whoever is in the book only by the word of another device of one's own, and wasn't in the group when that came, has to be there
  before that device is removed. Otherwise they're asked about like anybody else. Until they're there no device passes the name on.
- Each message of whoever took somebody out names them for a month, and says until when that device had heard nothing else
  (`still`). If that's ten minutes or more after the time at which somebody else is said to have let them in again, they're out: whoever took them out would have heard of it. Without this two
  members and the server could keep the first of them in the group, for some of it, after both were taken out.
- Whoever was in the group before and is named again counts once they're there. Whoever isn't there, and was named only by
  people who are out by now, counts as never named: the word of somebody who is still there can come later. Nobody passes on a name before that person is there, except whom they let in
  themselves.
- The numbers count as they are, up to 2^40, in whatever order they come. A limit that hangs on what a device knows already would
  let a member raise them in steps that everyone present accepts, and all would be strangers for whoever joins later.
- What only the person whose invitation was accepted says about who is out, and may not decide, counts on this device and
  isn't passed on.
- Which chats are for two is a list on the server. A device writes down that a chat is a group when it makes one, accepts
  an invitation to one or writes there, and a chat with a book is one. After that the list can't turn it into a chat for two,
  where nobody looks who let somebody in.
- The book stands in the account too, signed in the same way, for one's other devices. With it stand the fingerprints of
  those by whose word somebody is in it (`heard`). A new device could have taken somebody else for one of them, so another device
  that knows them better leaves such a note out and writes its own. Once a device of the user was removed, neither
  this note nor the user's own words in the group count any more, because that device can sign them too. The others then tell each
  other what is in their books encrypted, all of it when they hear of the removal and after that each time that something is new
  there, until all have it. With it goes who is in there only by others' word, and as whom the device knows those: another
  one that knows them as somebody else leaves that part out.
- When a device hears from an older one that somebody is another person than the one it saw, whom that one brought in goes out
  of its book again, and everybody's words are read once more.
- The groups that a device had before this began with everyone who was in them.

If someone is in the group and not in the book, nothing is sent there and no call key goes to them, until the user
says that they belong there or takes them out. The words go to the server before the invitation. In a new group they
come a moment after it, so the app waits for them for up to five seconds.

`who` says as whom the signer knows these people. Someone who joins sees most of the others for the first
time and has only the server to ask who they are, so it could show them a false Carol. If somebody in the group
knows a Carol and nobody knows this one, that counts like a changed identity: nothing is sent, and no
call key goes to her, until the user has compared pictures with her or says that it's fine. Whoever knows a member only from
this group doesn't say so: that's what the server showed them, too. When someone starts over, the others
sign it anew once their users have accepted that.

Whoever starts over with a new identity on a new device has no book that they can believe. The app asks once in
each group whether the people there belong in it.

### What people are called

The server keeps everyone's name and could give two people in a group each other's. Everything that one of them
writes would then seem to come from the other. So each message says next to its content, inside the encryption, what its
sender is called and since when: `"io.github.orion2809.name": {"name", "at"}`. The newest of these counts wherever
the app shows a name, whatever the server says. Whoever gives themselves a new name also sends an encrypted event with
nothing else in it, so that the others know it before the next message. Until somebody has written something, their name is the server's word.
A chat for two is always called like the person in it. A name that stands on the server for it is ignored, because the app never gives it one.
If two people in a chat have the same name, their addresses stand beside it, and those who wrote there and left count as well.
Such words, and the two kinds below, count from an approved device of an identity that the user has accepted. While
somebody shows a new identity, they keep the name that they had. A device that the user removed has nothing to say any more.
A group's name could be swapped with another one's as well, and what was meant for one would go to the other. So whoever
gives a group its name signs that too, as `named` in the words above, if they may name it.
It also counts from whoever's invitation this user accepted, as long as nobody has said one who may: they pass on what an admin
said who may have left since. This user doesn't pass that on. A name has 255 letters at most.
And when nobody who may name the group says its name any more, another admin's app does.
Pictures of people and groups lie on the server for everyone to see. So the name comes with
`"picture": {"url", "hash"}`, the SHA-256 of the file, and `pictured` in the signed words is the same for a group.
The app shows no other file, or the first letters of the name if the server gives one. Until somebody has said what they look
like, it's the server's word. The address stands on the page about each person.

How long messages stay is a setting on the server, which could write “off” there, and nothing would go any more. So
whoever sets it says it encrypted first, and each message in the chat says it again: `"io.github.orion2809.timer":
{"seconds", "at"}` in its content. The newest from somebody who may set it counts. If the server says something shorter, that
counts, unless people said it after the server wrote that: it can make messages go earlier, and everyone sees that above
the text box, but not later. Who may set it is the server's word, so they also have to belong in the group.

Whoever takes somebody out says so in the chat as well, encrypted, and so does whoever leaves
(`io.github.orion2809.out`). It counts from the person whose invitation was accepted, from admins, from one's own devices, and from
the one who is out. Whoever is out themselves has nothing to say about others any more. If the server hides that they are gone, nothing is sent any more until the user decides, as with
someone whom nobody let in. The server could keep this message back for as long as it likes. So the same goes to every device of
everyone who is left, one by one, and each message in the group says for a month who was taken out of it, up to twenty people. A time at
which somebody was let in that lies ahead counts as now here, too, or a server with a clock that is years ahead could make a word
that nobody can take back.

What stays: who is an admin is the server's word. It can hide from this user that somebody became one, and then also
whom they took out. A member who works together with it can let in whomever they like, as they could pass everything on themselves.

## 7. Calls

Calls, two people included, go through LiveKit with its frame encryption on.

- Each device makes a random 32-byte media key per call and sends it to every device in the
  call inside a v3 message. The message names room, call and key index. Whose key it is comes from the
  authenticated sender of the message, not from its text. Keys and rings from someone whose identity
  changed are refused until the user accepted it.
- Each time a device joins, it makes a random name for this visit and writes it beside the call in the chat. A
  key counts only if its message names the present visit of the device that gets it. The server can hold such
  a message back, because an Olm session keeps the keys of skipped messages, and could otherwise pass it on days
  later, list the sender in the old call again, and play what it recorded then as if it were said now.
- Key messages are numbered (`made`). One that is older than what a device has from that sender doesn't count, or
  a key from before somebody left could come back, and whoever left could speak in the sender's name.
- New key when anyone joins or leaves. The others drop the old one ten seconds after the new one came.
- Each encrypted frame plays once, so the media server can't play again what someone said earlier. When a
  connection is made anew, the next one is told which frames the last one played. The server
  can still hold a frame back and pass it on late.
- The media server names the tracks. If it gives two lines one name, LiveKit's client opens both with the key of one
  person, and what they say plays under the other's picture. In our decrypting part a line's name has its
  person's in it.
- Frames aren't signed. Everyone in a call has everyone's current key, so someone in the call who
  also controls the media server could speak in another member's name. Nobody else can.
- A device that gets frames it has no key for asks their sender again, in a v3 message. The sender
  gives its current key only to a device that this key was made for, so nobody gets an older one. If the device asks for
  another visit than the one that the key was made for, everybody gets a new key first. The chat's server can hide that somebody
  left and came again, and then the media server could play them what was said before with the same key.
- Per-participant keys with HKDF derivation, not a shared password with PBKDF2.
- No fallback: if frame encryption is not active for a track, the app does not play or publish.
  LiveKit's client believes the media server about which tracks are encrypted, so ours tells the
  decrypting part that all of them are. Only people whom the chat lists as in the call are heard.
- A muted microphone or a camera that is off can only be switched on by the person, and moving to
  another call or connection leaves both as they were. The app doesn't join under a name that isn't its own.
- Frames use AES-GCM with 256-bit keys. LiveKit's default is 128.
- A few codec bytes of each frame stay readable (1 for audio, 3 to 10 for VP8), and so do timing, the
  sizes of pictures, and who is muted. All packets of sound are of one size, one goes out every 20 ms
  whether someone speaks or not, and the loudness that WebRTC writes beside each is left out. So nobody
  on the way sees who speaks when. Each device hears that for itself.
- The media link itself (DTLS-SRTP) stays classical. It only wraps frames that are already
  encrypted, so breaking it later reveals call metadata, not content. The same holds for the connection on which the web
  view speaks to LiveKit, on systems whose web view has no post-quantum TLS yet.
- LiveKit needs a ticket per user. `app/call-token` is a small service of our own: it checks a proof
  from the chat server and never sees a key. A ticket opens the door for one minute, and LiveKit
  learns a hash instead of the room's name.
- Rings and declines go straight to people's approved devices in v3 messages. A ring names its call, rings only if
  its sender is in that one, and leads there. Whether it's over goes by the latest time that the server ever
  showed: it can't set its clock back and let a ring from this morning ring once more.
- Tested: someone let into the media room by the server itself receives the data, and decodes no
  picture ([result](evidence/interface/outsider.json)). Their decoder may make a frame of noise.
- Whoever is removed from a chat gets no new key: the device that removes them makes one at once, the
  others when the server tells them. The media server doesn't throw them out, though. They can stay
  connected, without sound or picture, and learn who is in the call. After half a minute the app says
  that someone is there. The next call has a new name, which only the chat and its server know.
- Everyone whom the chat lists in the call gets the keys, so everyone listed is shown, also when the media server doesn't say
  that they are connected ("Not connected"). Somebody in the call can pass their keys on to one more connection under another
  name. If that lasts, the app says who it is and that this device may hear and see everything. A media server that helps them
  can hide that connection, as somebody in the call can also pass on what they hear.

## 8. Identity and signatures

Ed25519 device keys and cross-signing stay. A forged signature is only useful at the moment
of attack, so it cannot open recordings afterwards. Since 29 December 2026, ML-DSA-65 stands beside
them: approved devices publish a certificate, the app wants one from new contacts and new devices,
one-time keys have both signatures, devices sign the sessions that they open, the emoji that people
compare depend on all of these keys, and "checked" needs a sealed note besides the signature
(section 8a). **Each message in a group is still signed with Ed25519 alone.**
To write in another member's name someone would need the group's key, control of the server and a way to
break Ed25519.

Only devices signed by their owner's identity receive keys (the SDK's identity-based
strategy). A changed identity stops sending until the user accepts it.

A device that someone removes from their account keeps that signature. The device that removed it gives it
nothing any more, neither keys nor secrets, whatever the server says about it later. That begins when the server says yes,
and also when its answer doesn't come or the app is closed before it: only a plain no leaves things as they were. It also tells the
user's other devices, encrypted (`io.github.orion2809.known`, 8a), and once more whenever it starts, and
they do the same. If the server still shows the device an hour later, each of them asks the user whether
it's theirs. If the user says so, it's one of them again, and whichever device had said that it was removed can't shut it out
any more, only make the app ask once more, and later once a week. The question names that device. So whoever has a stolen device can't use
this to keep the others apart for good. Contacts go by the server's list of devices. A server that goes on showing a lost device
keeps it in the conversation with them until its owner starts over with a new identity.

Whoever holds such a device also keeps the keys of the identity that were on it. With the server's help they can approve
another device under a new name, and sign what an account says about itself (6c, 8a, 8d). So once a device was removed,
the app asks about every new one at once and not an hour later, and tells it nothing (8a) before the user has said that it's theirs.
Until then it isn't believed either: a new key for the backup from it waits, and what it says about deleted chats, removed devices and
people doesn't count. The user's other devices give it no keys of messages either. The answer is for the key that the question was about, not for the device's name. A device that was there for a
while and is gone again is still asked about, and one that comes after it doesn't begin a new hour. A new device takes the
ones that it finds for known, but only until an older one tells it which ones that has seen.
The removed device also has the key of the backup. Whatever comes after its removal goes there under the same key, until the user
makes a new recovery key. So with the server's help it reads on until then, and the window that removes a device says so.
It could also put room keys there that say they come from a contact. So until then the other devices still write to that backup, but
take nothing from it. When a new key takes over, each device remembers the name of the old one (a hash) and hands these names on with the
new key. An old key never comes into use again, whatever backup the server shows and whatever message it held back,
and a device that has heard that its key is over closes nothing more with it, also while the server hides the new backup.
A device says of the key that it gives to another one whether it made that key itself. One that is only passed on counts for a
device that has none yet, and takes no other key's place: the removed device can have made it, and an honest one that hasn't heard
of the removal would carry it on. That nothing is taken from a backup is remembered by the name of its key, whatever happens
to the backup meanwhile, and it's looked at once more right before room keys from there come in. With a key goes the list of the
devices that have it. So each device sees by itself that a removed one has a key, also a newer one than the device had that removed it.
What another device says about removed devices and old keys is limited in number and form, and a time that is still to come
counts as now: the one that says so can be the one that is about to be removed. What it says about blocked people and
deleted chats has a limit for each device, so that one can't keep out what the others say. And somebody whom only
another device named for a group has to be there before that device is removed (6c).

What stays: as long as the user hasn't removed it, a device in the wrong hands can do what the user can, also say as whom it knows a contact,
empty chats, or say that a device was removed which never was. That one's word takes the senders off messages that came from the backup.
A new device that opens the backup before it has heard who was removed can't know better. So each key remembers which backup it
came from and when. Once the device hears that somebody else could write there since then, those keys say nothing any more about
who sent them, here and in the next backup; a copy that comes another way does. The same goes for the notes about people (8a): a removed
device still has the keys that seal them. So a device that knows of a removal takes in no more of them, and takes back what they
have said since; what the others know they say themselves, encrypted. And a device that was there before this one gets
the key of a new backup only once a device that speaks to this one knows it.
A copy of the app's folder is the same device twice. Both have the same sign-in, and once that is renewed, which happens every
few minutes, only one of them has it. Whoever knows the password signs in once more there and ends the other's. But the other one still has
the same keys, and can open what is sent to that device if it gets hold of it. So the app says that there may be a copy, and
what ends it: a new password, signing out and in again, which makes another device, and new keys.
Only a new identity ends all of this for good. That a device was once compared with pictures ends with the identity, too: a
device counts by itself only from the comparison until its owner has another identity, and gets none of the new private keys. A backup key that another device sent is thrown away then, too, if it still waits.

## 8a. Certificates

Beside each Ed25519 key of an identity or device stands an ML-DSA-65 key (FIPS 204), made from the
same 32-byte seed, so there is nothing more to store, back up or hand over:

    seed = HKDF-SHA-256(salt = none, ikm = Ed25519 seed,
                        info = "io.github.orion2809.nacre/ml-dsa-65/seed/1/" || role, 32 bytes)
    role = "master", "self-signing" or "device"

These keys only sign labelled messages, with the label as ML-DSA's context and fresh randomness in
each signature. Ed25519 signs the same bytes. Lengths are 4 bytes, big-endian.

    M = "io.github.orion2809.nacre/signature/1" || 0x00 || len(purpose) || purpose
        || len(field 1) || field 1 || ...

| Purpose | Fields | Signed by |
|---|---|---|
| `identity` | user ID, then Ed25519 and ML-DSA key of the master, then of the self-signing key | Master key, both kinds |
| `device` | user ID, device ID, SHA-256 of the `identity` message, the device's Ed25519, Curve25519 and ML-DSA keys, SHA-256 of what the device signs with Ed25519 (canonical JSON of its keys) | Self-signing key, both kinds |
| `device that signs its keys` | The same | The same |
| `one-time key`, `fallback key` | user ID, device ID, the device's Ed25519 key, the Curve25519 and the ML-KEM part of the key | The device's ML-DSA key. Its Ed25519 key signs the JSON as before |
| `session` | user ID, device ID, Ed25519 and Curve25519 key of the signer, the same of the other device, session ID | The signer's device, ML-DSA only. X25519 proves it inside Olm as before |
| `fingerprint` | user ID, Ed25519 and ML-DSA key of the master | Not signed. Its SHA-256 names the identity |

The certificate is one more entry in the `signatures` of a device's keys, named
`io.github.orion2809.certificate:<device ID>`. It is unpadded base64 of 12,603 bytes: version `0x02`,
the ML-DSA keys of the master and the self-signing key, Ed25519 and ML-DSA signature of `identity`,
the device's ML-DSA key, Ed25519 and ML-DSA signature of `device that signs its keys`. An ordinary Synapse keeps it and shows it to everyone.
Version `0x01` had a `device` statement in its place. Only apps from the first hours made it, before their
one-time keys had two signatures. It counts for nobody any more: a server that kept one could hide a device
for a moment and show it again without what its newer certificate promises.

A device makes its own certificate as soon as it has the private master and self-signing keys. At
every start and after every upload it looks at what the server shows of it, and uploads the certificate
again if it's missing or wrong, at most three times until the next start. After that the app says that the
server doesn't show the user's security keys to others. It certifies only what it says of itself, not what
the server shows. The certificate stays out of encrypted messages, which would grow by 22 KB each.

What the app does with the certificates of others, always on top of the Ed25519 checks:

- **New contact:** only devices with a valid certificate count, from the first day.
- **Contact from before:** goes on as before until the first certificate comes. That one is accepted
  without asking, like the first master key, and its fingerprint is pinned. Later devices need one
  too. Devices that were there before still count without one, as their keys can't change any more, until
  they show their first one. After that they don't go back.
- **Another fingerprint** counts as a new identity: sending stops until the user accepts it, and an
  earlier comparison no longer counts. What the new identity writes stays closed until then, too. If the
  server shows the earlier one again, it stays closed for good.
- **The user's own identity:** a device that has the master key knows the fingerprint itself. One without it
  goes by what was compared or what the recovery key brought. If the server shows another fingerprint under
  the same Ed25519 master key, no device of the user's counts as approved and nothing is sent.
- **A certificate that is gone:** what was checked once still holds for the same device keys. So a server
  that throws certificates away changes nothing for devices that the app has seen.
- **One-time keys:** from a device with version `0x02` the app asks only for keys under the name
  `io.github.orion2809.signed_curve25519_mlkem1024_mldsa65`, and takes one only with both signatures.
  Once it has seen that version, it never goes back to the older name for that device. So a server can
  refuse to give a key, and nothing else.

- **Sessions:** a device with version `0x02` also signs its Olm sessions. Without its signature nothing
  that comes over a session counts, and nothing is sent over it. The app keeps with each session which device
  proved itself: user ID, device ID and Ed25519 key. For any other device with the same Curve25519 key the
  session proves nothing.

An Olm session ID is a hash of both devices' keys and all that the first message chose, so a signature
over it is good for that session only. It travels inside the encrypted messages as
`io.github.orion2809.session_signature`, in each one until the other side says with
`io.github.orion2809.session_proven` that it knows. That's when it has checked the signature, or when
it opened the session itself with a one-time key that had both signatures. The other device then holds a
lasting proof that the two had a session, though of nothing that was said. The server never sees it.

Sessions from before a device had its certificate aren't used to send it anything; the app opens a new one.
Nothing is taken from them either once the app knows that the device signs, also not what was still on its
way: a server could hide the device and show it again, and a time without signatures would start anew.

Such messages come only once, and often before the server has shown the sender's device. The app then
keeps them closed and asks for the device. It opens them in their order as soon as the sender's identity
vouches for it, also after a restart. It keeps up to 100 for one person and 1,000 in all, for 30 days, and
if there are more, the oldest of whoever has the most go.
What a new contact's older app sent before the update stays closed, since nothing proves it.

While older apps count, a device of one's own that was there before still gets the account's secrets without
a certificate, as it does today. Someone who can break Ed25519 and X25519 at that very time could take its
place. This ends together with the older apps.

A device publishes its one-time keys under the new name only, and its fallback key also under the
older one, for the apps that know no other. After the update it makes new keys in the same step as
the new certificate, which then never promises keys that aren't there.

**What the app says and does** when someone's keys lack something (`trust.rs`, `Keys`):

| Their devices | In the chat | Messages and calls | Shown as verified |
|---|---|---|---|
| Known from before, no certificate yet | A quiet line: they use an older version | Go on | If they were compared, yes |
| New, approved with Ed25519 alone | They have to update first | Not sent | No |
| They had certificates, and no device that counts is left | Their security keys are incomplete | Not sent | No, also if they were compared |
| At least one counts | Nothing | To the devices that count, and no others | If they were compared |

In a group the others go on, and the chat names who gets nothing. The check runs before a message goes into the
queue and again when it leaves it. Whoever was compared before the certificates came stays verified, and
their page says which comparison it was and offers a new one.

**Comparing emoji.** In Matrix the emoji depend only on an X25519 exchange, so someone who can break that
could sit in between and give both sides the same ones. Here two hashes go into the text that the emoji
and the numbers are made from, one for the device that started and one for the other:

    ... | flow ID | H(starter) | H(other)
    H = SHA-256 of a labelled message, "compared device", with fingerprint of the owner's identity,
        user ID, device ID, the device's Ed25519, Curve25519 and ML-DSA keys

- Each side makes both from what it holds when the comparison starts. If the emoji are the same, so are
  the keys. The other messages stay as they are: one side commits to its X25519 key before it sees the
  other's, so whoever is in between has one try in 2^42.
- Only what went into H gets marked as checked. If the server shows other keys meanwhile, nothing is.
- This way has a name of its own, `io.github.orion2809.curve25519-hkdf-sha256.hybrid.1`, and the app offers
  and takes no other. With an older app, or a contact who has no certificate, the comparison ends with
  "unknown method" before any emoji show up.
- A new device of one's own has no certificate yet. It shows its ML-DSA key in its request for a
  comparison or in its answer, as `io.github.orion2809.ml_dsa_65`. The key needs no signature, as H covers
  it. After the comparison the older device treats it like one with a certificate, so the account's
  secrets reach it over signed sessions only. With these it makes its certificate.

**Who was compared.** In Matrix that is an Ed25519 signature on the person's master key, and a server
throws away any other signature there. It's still needed. In addition, each device wants a note that it wrote
itself or that another device of the user has sealed. These are in the account's data, one for each contact:

    type:       "io.github.orion2809.checked." || hex(HMAC-SHA-256(name key, user ID), first 16 bytes)
    content:    { "nonce", "ciphertext" }, XChaCha20-Poly1305 with the type as associated data
    keys:       HKDF-SHA-256(salt = none, ikm = seed of the user-signing key,
                             info = "io.github.orion2809.nacre/checked/1/" || "name" or "seal", 32 bytes)
    plaintext:  JSON with the user ID, the fingerprint, whether it was compared, whether the user decided
                it or a device just saw it first, and when; padded to 1,024 bytes

- **Without a note, or with one that can't be opened, nobody is shown as checked,** whoever has signed
  what. Such a signature doesn't stop anything either.
- **Notes about people who were only seen** let a new device start with the fingerprints that the others
  know, and not with what the server shows first. If the server shows another one, the app asks. A decision
  of the user counts for all their devices. Of two decisions the later one counts, and a decision
  counts more than what a device just saw.
- **A comparison from before the certificates** carries over when a device that knows of it sees the
  first certificate: the key that was compared has signed the ML-DSA key. The note says that it was made
  before, and a new comparison replaces it. This is as good as that comparison if nobody could forge
  Ed25519 at that time.
- **The server** can hold a note back or show an older one. It can't make one, change one, or put one in
  another's place. It sees how many there are and when they change, and no names.

Only devices that the user approved have the seed that these keys come from. One that was removed keeps it, so after a removal
the notes don't count any more (see above). Who makes a new identity
begins with new notes.

**What a server could still do with that** is to keep all of it from a new device, or show it an older state that the user
signed once: somebody else as a contact, or somebody in a group who was taken out since. So as soon as a device sees a
new approved one of the same user, it sends that one `io.github.orion2809.known`, encrypted for it: the fingerprints
of the user's contacts, who belongs in each group (6c), whom each chat for two is with, whom the user blocked (8d), how long messages stay (6c), which
devices were removed (8), and which chats and messages were deleted in the last 400 days. If the
server shows the new device other people than that, they count as changed: the app asks before anything is sent, and what they
write from then on stays closed until the user has said that it's them. If the server gives no key for the new
device, the other one tries again until it could tell it.

Any approved device can say who somebody is, also one that turns out later to have been in other hands. So each
device keeps what it knows itself apart from what the others say, and with each word the device it's from, those that
it came through, and when each of them said it. Once one of them is removed, what came from it since it was in other hands
goes, here and wherever it was passed on, and everything else stays. What the user decides on a device is that
device's own, and a stranger's “compared” doesn't come in with it.

A backup that somebody else could write to doesn't say who sent a room key. So a device that has such keys asks the user's
others, encrypted (`io.github.orion2809.senders_ask`: the sessions by their rooms), each once about the same ones. They
answer (`io.github.orion2809.senders`) with the sender of each session that came to them from its sender, and that nobody else
has passed on as theirs. The messages are signed with the key that a session is called by, so the name of the session and
its sender are all that it takes. What a device said goes again if it's removed, back to the time since when it was in other hands.

What stays: until an older
device has been online once more, and for whoever has only one, the server's word is all there is.

The app stores the result of the check and not the certificate, which would be read for each message.
After the update it asks the server once for the devices of everyone it knows.

## 8b. Deletions

In Matrix a deletion isn't encrypted, so a server can make one in anyone's name. Everyone's device
would then drop the message, and it may be the only copy (section 6a). So a deletion carries a proof in
the field for its reason:

```
reason:  "io.github.orion2809.deletion.2:" || base64(Ed25519 signature) || " " || name || ...
signed:  "io.github.orion2809.nacre/deletion/2" || "\n" || user || "\n" || room || "\n" || event || "\n" || name || ...
```

A name is the session and the index that the message was encrypted with, which the server sees anyway. It's
there because the server numbers the events: it can show someone two messages under each other's number,
and the deletion of one of them would take the other. A device takes a message away only if it has one of
these names. There's more than one if the message went out more than once. A device that couldn't open the
message signs without names, as version 1 did (`deletion.1:`, `deletion/1`), and that only says the number.
The server has all of those that were ever made, and could show one again with a new message under the old
number. So next to the mark below stands `"io.github.orion2809.named_deletions": true`, and then a deletion
without names doesn't count. The names of a message that can't be opened yet can still be read from it, and
a deletion without them waits until it's open.

The key is the person's self-signing key. All their approved devices have it, and it stays when a device
goes. The signature of an identity that isn't the one that was known doesn't count until the new one is
accepted. Such a deletion waits on the device, and then the message goes.

Next to the content of each event, inside the encryption, stands `"io.github.orion2809.signed_deletions": true`.
For such an event only a deletion with its sender's signature counts. That of a member who may delete what
others wrote doesn't: who may is what the server says, and it could make such a member up. They can still
clear away a disappearing message whose time is over, because no app shows it any more. Every approved device
sets the mark, also if another one of the sender has an older app that can't sign deletions yet. Events
without the mark are from such an app: a deletion counts if it comes in the name of the sender, or of a member
who may delete messages.

A server that forgets messages after a while keeps a deletion of a forgotten one to itself, and all devices
still have the message. So the app asks whether the server has the message, and if not, it sends the deletion
as an encrypted event of the type `io.github.orion2809.deletion`, with the message's `event_id` and the same
`reason`. It counts only from the message's own sender.

A deletion can come before its message, or while the message can't be opened yet. The server gives out the numbers, so
it could also make that up. Nobody knows then whether the message asks for a signature. So the deletion waits on the
device until the message is here and open, and only then it counts or doesn't. A message that comes without its words,
because the server says that it was deleted, shows as "The server says that this message was deleted" unless its sender's
signature is there.

When a device clears a message away before the server has heard of it, its signature gets lost now and then, and the device signs
anew later. It does that only for a message of its own user that was open on this device. What the server shows as deleted from the
start gets no signature, or the server could have any message deleted on all devices.

What the server can still do: hold a deletion back, and drop a message that a device hasn't seen yet, which the chat then says (8c). It
can also take a message and say that it refused it. The app then shows "Not sent", and whoever writes it anew can't know
that the others may get the first one, too. A device that was removed keeps the key until its owner starts
over with a new identity, so together with the server it can sign deletions. Like messages in a group,
deletions are signed with Ed25519 alone. Whoever breaks that and also controls the server could delete, and
still read nothing.

## 8c. Messages that the server leaves out

A member with an app of their own making can encrypt two texts for the same place, and a server that helps them can hand one to
some and the other to the rest. Nobody notices that by itself. But a reply and a reaction hold a fingerprint of what they're
about: `"io.github.orion2809.answers.whole"`, SHA-256 of the sender, the kind, the words, the files with their names and keys, the
salt, and what that message answers itself. A reaction doesn't show with words that its sender didn't see, and the chat says above
them that somebody reacted to other words; a reply says that it answered something else. That's about the first words. Later changes of a message aren't in it, and the message says that it
was changed.

Nobody can make a server pass a message on, but it shouldn't go unnoticed. Next to the content of each event, inside the
encryption, stands `"io.github.orion2809.after"`: the session and the number of the last message that this device sent
to the chat and that the server took. A message that was tried more than once is encrypted anew each time, and its sender
can't know which one the others got. So all of them are named then, up to 15, or a server could keep a message from ever
being named by failing the first time.

A device that has a message, and not the one named in it, says in the chat that something from this person is
missing. It says so only if nothing else explains it. So it says nothing if

- it had that message in the chat before, and it's gone since. To have opened it isn't enough: a new message under the
  number of an old one is opened, and dropped,
- it never had its key, or has nothing older from the same device: it came to the chat later,
- there's a gap in the chat that is still being filled,
- something encrypted was deleted there, or can't be opened, which the chat shows by itself,
- this user had blocked the person then,
- it's more than 25 days old, so that the server may have deleted it.

The app looks at the newest 500 messages that it opened, or at as many as somebody has loaded by scrolling, up to 4000. Things that
aren't encrypted don't count for that, or the server could push a gap out of sight with things that no chat shows. After 50,000 such
things the app looks no further, because a phone has to go through all of them.

What stays: nobody notices as long as the server holds back everything that comes after it, too. And the last message
before someone stops writing has no next one that names it.

The server also says when a message was sent, and it can pass one on hours later. "Yes" would then answer another
question. So `"io.github.orion2809.written"` stands next to the content as well: when the device encrypted the message,
in milliseconds, by the server's clock as the device knows it. If the server's own time is more than ten minutes away
from that, the chat shows above the message when it was written. It does so too if the server tells the true time, but
only after it had passed on something that was written more than ten minutes later. A device that isn't sure of its clock, because it was
set or hasn't heard from the server since the start, leaves the time out, and then nothing is said.

The order in the chat is the server's word as well. If a message stands behind one of the same device that names it, the
chat says that it was sent before. Between two devices it can still do so within ten minutes, and nobody
is told. Of several changes of a message the one counts that was written last, wherever the server puts it: within a session
that's the higher number, and otherwise the later time inside the encryption. If one says that it was written more than two
days after the server got it, the server's time counts, and the chat says so above the message.

All of that is the word of the sender's app, and the chat says so: an app of somebody's own can write any time into a
message, or name one that was never sent.

If the server hands both of the two texts for one place to everyone, both show, and the one that a device opens second says
that there are two.

In a chat where messages disappear, a server can say of one that it was deleted when its time was over. Then nothing shows
in its place, and nothing is said about it.

## 8d. Whom somebody blocked

The list `m.ignored_user_list` lies on the server, because the server holds back what these people write, and because
the person's other devices need it. The server could write anything there. So next to it stands
`"io.github.orion2809.signed": {"words", "signature"}`: for each person who is blocked, or was once, since when that's
so, signed with both keys of the identity (6b) for the place `!blocked:nacre`, which is no chat.

Each device keeps its own copy, and the app goes by that alone. From a signed list it takes what is newer about each
person, so an older one that the server shows again changes nothing, and two devices can write at the same time. If the
server's list isn't what the device has, the device writes the right one, at most every 20 seconds. That nobody is
blocked is signed too, right after the account is made.

The server never sends what somebody did while it took them for blocked. When they're let through again, the app looks
for what they changed or deleted meanwhile, once the server's list doesn't name them any more.

What stays: a new device has only what the server shows it at first, and that can be an older signed list. The settings show
whom it blocks. A list without a signature counts nowhere. Lists from before this version have none, so the devices that have
such a list take it over from their own disk, and sign it.

Which chats are muted or archived goes the same way, as `io.github.orion2809.aside` for the place `!aside:nacre`. The push rules
and tags are still set, for other apps, but nobody goes by them here. Whether read receipts are off is in there too, for somebody
who signs in on a new device and has no other one left.

## 8e. Notes in a chat

Who comes, goes, gets another name or changes the chat stands in events without encryption, so the server can write them in
anybody's name. The app shows that something happened, but none of the words: a new name of the group only if that's what the
group is called by its signed name (6c), and a new name of a person only if they say it themselves, encrypted.

## 9. No silent downgrade

The app speaks v3 only. There is no negotiation to attack.

| Attempt | Result |
|---|---|
| Server hides v3 from a device's `algorithms` list | The list is signed; signature fails |
| Server returns a classical one-time key | Not requested; refused by type |
| Server returns no key, or a changed one | No session; the user is told; nothing is sent when nobody in the chat could open it |
| Server lists a made-up device, or none | Only devices that a person's identity approved count as reached |
| Someone sends an Olm v1 first message | Refused; no session made |
| Room set to another algorithm | App refuses to send |
| Server shows a message once more, as another event | Left out: the device remembers which event each message came as |
| Someone passes a group session's key on as their own | Changes nothing for its real owner: each person's messages are held to the device that sent us the key in their name |
| Server deletes a message that the device has, or sends it with other content | It stays as it is. A deletion needs the signature of its sender (8b) |
| Server puts someone into a group | Nobody in the group let them in, so they get no key and nothing is sent there until the user decides (6c) |
| Server shows someone who joins a group a false identity of a member | The person who let them in signed as whom they know the member. The app asks before it sends anything (6c) |
| Server hides that somebody left a group or was taken out | It's said in the chat, encrypted, too. Nothing goes there until the user decides (6c) |
| Server gives two people, or two groups, each other's names | Each message says what its sender is called, and whoever names a group signs that (6c) |
| Server blocks or unblocks somebody in a person's name | The person signs the list, the device keeps its own (8d) |
| Server keeps a message to itself, passes it on hours later, or changes the order of what one person wrote | The next message names it, and each says when it was written. The chat shows it (8c) |
| Server passes on an older change of a message after a newer one | The one counts that was written last (8c) |
| Server deletes a message in its sender's name before the others have it | The deletion waits for the message, and needs the signature if that asks for one (8b) |
| Server says that someone isn't in a chat any more | The chat stays on the device, read only. It goes only when its owner deletes it there, or another approved device of theirs says, encrypted, that it was deleted |
| Server answers with another message when the app asks for a quoted one | Refused if it has another ID. An encrypted reply also carries a fingerprint of the message it answers, and one that doesn't fit isn't shown. Every message has 16 random bytes inside that go into it, so nobody finds the words of a message that is gone, or from before their time, by trying them |
| Server gives a message another event ID, or that of another message | A change or a reaction says inside the encryption which message it belongs to, by the session and the number in it. It isn't shown with any other. A message that went out more than once, because the answer was lost, has a name for each time, and the change gives all of them |
| A member encrypts something that looks like news from the server, with a state key for example | Only the kind, the content and the chat count of what was encrypted |
| Server keeps the note with a new backup key from the other devices | This device uses the new one alone. The others go on with the old one as long as the server hides everything about the change from them. Whoever thinks that somebody has the old recovery key signs the other devices out as well |
| Server shows another identity in a contact's name for a while | What that one writes stays closed until the user says that it's them, also after the real one is back (8a) |
| Server switches key backup on | Ignored |
| Contact uses an ordinary Matrix app | Shown as not reachable securely |

Consequence: v1 does not chat with Element users. Allowing that would need a visible,
per-chat "not post-quantum" mode. This is the owner's product choice.

There are no Olm v1 sessions to migrate: a new app starts with new devices. Section 8a says what happens to
v3 sessions from before the certificates.

## 10. Sizes

| Item | Olm v1 | v3 |
|---|---|---|
| One-time key, public part, base64 | 43 bytes | about 2.1 KB |
| ML-DSA-65 signature of a one-time key, base64 | none | about 4.4 KB |
| Upload of 50 one-time keys | about 10 KB | about 340 KB |
| Fixed cost of a normal key message, base64 | under 0.1 KB | about 3.1 KB |
| Fixed cost of a first message, base64 | about 0.2 KB | about 3.9 KB |

A session's signature adds about 5.9 KB to each message that has it, so the app puts at most 100 such
messages into one request, and not 250.

Measured before base64: an empty first message is 2,951 bytes and an empty later one 2,365. A
group key adds about 1.5 KB. All fit below Matrix's 65,536-byte figure. Synapse accepts
unknown one-time-key algorithms by name, which is how it stays unmodified; the tests run against
an ordinary Synapse 1.167.1. Sharing one group key with 300 devices is about 1.8 MB, and twice that if all the sessions are new.

Speed, on one core of the test computer, with the portable ML-KEM code:

| Step | Time |
|---|---|
| Start a session with someone | 0.30 ms |
| Accept one and open its first message | 0.42 ms |
| A message and its answer, each with a new ML-KEM exchange | 0.77 ms |

A phone is slower, but a chat of 300 devices still costs well under a second when its key changes.

## 11. What servers still see

Accounts, devices, IP addresses, room membership and who let whom in, room names and avatars unless encrypted
state is used, who sends when, about how long a message is (filled up to 1536 bytes, a longer one to the next 256, or an eighth of a long
one) and how large a file (a sixteenth more at most), read receipts, that someone is typing, who calls
whom, when and for how long. [PRIVACY.md](PRIVACY.md) has the whole list. The app must not claim otherwise.

## 12. Building blocks

| Part | Choice | Review status |
|---|---|---|
| ML-KEM | `libcrux-ml-kem` | Partly verified by machine proof: most of the portable and AVX2 arithmetic, only some of the shared high-level code, almost none of the ARM NEON code (its own status table). Pre-1.0. A 2025 bug on some ARM chips gave wrong secrets (RUSTSEC-2025-0133, fixed) |
| ML-KEM cross-check, tests only | RustCrypto `ml-kem` | States it was never independently audited |
| ML-DSA | `libcrux-ml-dsa` | Machine proofs for the arithmetic, not for the top level of signing and checking. Pre-1.0. Two mistakes in checking signatures were found in 2026 and fixed before the version in use. Checked here against NIST's vectors, RustCrypto and OpenSSL |
| X25519, Ed25519, AES, HMAC, HKDF | those vodozemac uses | vodozemac had one audit, by Least Authority, of an earlier version; our changes have had none |

Phones are ARM and would by default run the unverified NEON code. Building phones with the
portable code instead is slower but better checked, so the app always uses that, and leaves the other code out. Two implementations
must agree on NIST's vectors, on ARM as well as x86.

Upstream floor: vodozemac 0.12.0 and matrix-sdk-crypto 0.21.0 carry the fixes for every
RustSec advisory listed against them on 23 December 2026. Track upstream security releases.

## 13. Tests that decide whether it works

1. NIST ML-KEM vectors; the two ML-KEM libraries agree on random and malformed input.
2. Fixed vectors for sections 4 and 5, recomputed by a separate small script.
3. Round trips; lost, repeated and reordered messages; long one-way runs.
4. Property test: any single changed byte in any message fails and leaves state untouched.
5. Remove either half (DH or ss) from the derivation: sessions must no longer agree.
6. Every row of section 9 as a test.
7. Fuzzing of all decoders.
8. Save and restore at every ratchet state.
9. End to end on Synapse: read its database and confirm only v3 and Megolm ciphertext.
10. Call on LiveKit: a client without the key gets no usable media; a leaver loses access.

## 14. Before any public release

See [RELEASE.md](RELEASE.md).
