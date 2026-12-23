# Post-quantum chat and calls on Matrix: encryption design

Status: draft 1, 23 December 2026. Nothing here is implemented or tested yet. No outside
cryptographer has reviewed it. It must not protect real people until that review is done.

## 1. Goal and limits

Someone who records all traffic today, and later owns a quantum computer, must not be able
to read messages, files or calls ("harvest now, decrypt later"). An attacker must break both
X25519 and ML-KEM to read content.

Out of scope for version 1:
- An attacker who already has a quantum computer *while a session is being set up* can forge
  Ed25519 signatures and impersonate people. Signatures stay classical in v1 (section 8).
- A compromised phone, a malicious app build, traffic analysis.
- Hiding metadata from the server (section 11).

## 2. Attackers considered

| Attacker | v1 answer |
|---|---|
| Passive recorder, quantum later | Hybrid key agreement everywhere a content key travels |
| Malicious homeserver or LiveKit server | Sees ciphertext; signed keys; no silent downgrade; can still block or delay |
| Network attacker | TLS outside, end-to-end encryption inside |
| Key theft at one moment | Forward secrecy, and healing at each change of direction, both hybrid |
| Active quantum attacker at setup | Not covered |

## 3. What carries secrets, and what happens to it

This is the core list. One missed classical path loses the whole promise, because message
keys that leak later open everything they protected.

| Path in matrix-rust-sdk today | Quantum-safe? | Decision |
|---|---|---|
| Olm session setup (3DH, X25519) | No | Replace: section 4 |
| Olm double ratchet (X25519) | No | Replace: section 5 |
| Megolm message encryption (AES-256, HMAC-SHA-256) | Yes, symmetric | Keep |
| Megolm key sharing, key requests, forwarded keys, secret sharing | Travels in Olm | Safe once Olm is v3 |
| **Server key backup** (`m.megolm_backup.v1.curve25519-aes-sha2`) | **No.** The server holds every message key wrapped to an X25519 key | **Off in v1.** A symmetric or hybrid backup later |
| Secret storage (recovery key) | Symmetric | Keep, for cross-signing keys only |
| **Sign-in by QR code** (X25519 channel that carries account secrets) | **No** | **Off in v1** |
| Emoji verification (X25519) | Authenticates, carries no content key | Keep |
| Encrypted files | AES-256 key inside the message | Keep |
| Shared room history bundles | Key travels in Olm | Safe once Olm is v3 |
| Dehydrated devices | Symmetric at rest, but its published keys are classical | Off in v1 |
| Call media keys | Travel in Olm | Section 7 |
| Local database | Symmetric | Keep |

## 4. Session setup

It follows the shape of Signal's PQXDH (revision 3, public domain) on Olm's existing 3DH.

Bob publishes one-time keys and a fallback key. Each is one signed object:

    "<alg>:<id>": { "key": X25519 public (EB), "kem_key": ML-KEM-1024 public (KB),
                    "fallback"?: true, "signatures": Ed25519 }

One signature covers both halves, so a server cannot pair halves from different keys or drop
the KEM half.

Alice checks the signature, validates KB as FIPS 203 requires, makes an ephemeral EA, and
computes `(ct, ss) = ML-KEM-1024.Encaps(KB)`.

    DH1 = DH(IA, EB)   DH2 = DH(EA, IB)   DH3 = DH(EA, EB)
    T   = SHA-256(label || IA || IB || EA || EB || KB || ct)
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
      H(i) = SHA-256(label || T(i-1) || T(i) || K(i-1) || ct(i) || K(i))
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

**Messages.** AES-256-CBC with HMAC-SHA-256, all 32 MAC bytes (Olm v1 keeps only 8). v3 uses its
own key-derivation labels, so no v3 key can equal a v1 key.

**One-way sessions** never heal, as in Olm. Open item: open a new session after a set age.

## 6. Groups

Megolm stays. It is symmetric, and its session key reaches each device through a v3 session.
It rotates every 100 messages or 7 days, and when someone leaves or a device is removed.
Within one Megolm session there is no healing; rotation is what limits a leaked key.
The Ed25519 key that signs group messages is classical and needed only at receipt.

## 7. Calls

Calls, two people included, go through LiveKit with its frame encryption on.

- Each device makes a random 32-byte media key per call and sends it to every device in the
  call inside a v3 message. The message names room, call, sending device, key index and time;
  receivers drop any that do not match the authenticated sender.
- New key when anyone joins or leaves; the old one is dropped after a short overlap.
- Per-participant keys with HKDF derivation, not a shared password with PBKDF2.
- No fallback: if frame encryption is not active for a track, the app does not play or publish.
- LiveKit's default frame key is 128-bit. The current webrtc fork has a 256-bit option; check
  that the SDK release we pin exposes it. 128-bit AES still meets NIST category 1.
- A few codec bytes of each frame stay readable (1 for audio, 3 to 10 for VP8), and so do
  timing, sizes, and who is speaking.
- The media link itself (DTLS-SRTP) stays classical. It only wraps frames that are already
  encrypted, so breaking it later reveals call metadata, not content.
- LiveKit needs a token per user. We write a small token service of our own instead of taking
  Element's, whose licence must be checked.

## 8. Identity and signatures

Ed25519 device keys and cross-signing stay. A forged signature is only useful at the moment
of attack, so it cannot open recordings afterwards. ML-DSA alongside Ed25519 is the next
version's work: it adds roughly 5 KB per signed key and changes verification.

Only devices signed by their owner's identity receive keys (the SDK's identity-based
strategy). A changed identity stops sending until the user accepts it.

## 9. No silent downgrade

The app speaks v3 only. There is no negotiation to attack.

| Attempt | Result |
|---|---|
| Server hides v3 from a device's `algorithms` list | The list is signed; signature fails |
| Server returns a classical one-time key | Not requested; refused by type |
| Server returns no key | No session; the user is told; nothing is sent |
| Someone sends an Olm v1 first message | Refused; no session made |
| Room set to another algorithm | App refuses to send |
| Server switches key backup on | Ignored |
| Contact uses an ordinary Matrix app | Shown as not reachable securely |

Consequence: v1 does not chat with Element users. Allowing that would need a visible,
per-chat "not post-quantum" mode. This is the owner's product choice.

There are no old sessions to migrate: a new app starts with new devices.

## 10. Sizes (calculated, to be measured)

| Item | Olm v1 | v3 |
|---|---|---|
| One-time key, public part, base64 | 43 bytes | about 2.1 KB |
| Upload of 50 one-time keys | about 10 KB | about 120 KB |
| Fixed cost of a normal key message, base64 | under 0.1 KB | about 3.1 KB |
| Fixed cost of a first message, base64 | about 0.2 KB | about 3.9 KB |

Payload is about 1.5 KB more. All fit below Matrix's 65,536-byte figure. Synapse accepts
unknown one-time-key algorithms by name, which is how it can stay unmodified; that must be
shown against a running server. Sharing one group key with 300 devices is about 1.8 MB.

## 11. What servers still see

Accounts, devices, IP addresses, room membership, room names and avatars unless encrypted
state is used, who sends when, message sizes, reactions and read receipts in part, who calls
whom, when and for how long. The app must not claim otherwise.

## 12. Building blocks

| Part | Choice | Review status |
|---|---|---|
| ML-KEM | `libcrux-ml-kem` | Partly verified by machine proof: most of the portable and AVX2 arithmetic, only some of the shared high-level code, almost none of the ARM NEON code (its own status table). Pre-1.0. A 2025 bug on some ARM chips gave wrong secrets (RUSTSEC-2025-0133, fixed) |
| ML-KEM cross-check, tests only | RustCrypto `ml-kem` | States it was never independently audited |
| X25519, Ed25519, AES, HMAC, HKDF | those vodozemac uses | vodozemac had one audit, by Least Authority, of an earlier version; our changes have had none |

Phones are ARM and would by default run the unverified NEON code. Building phones with the
portable code instead is slower but better checked; decide after measuring. Two implementations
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

Outside review of the protocol and the code; the owner's choices on section 9; licence
notices; encryption export and app-store forms, which are the owner's to complete.
