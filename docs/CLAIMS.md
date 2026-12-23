# What the app may claim (checked 23 December 2026)

Do not claim "first post-quantum chat" or "first post-quantum calls".

- **Zoom** announced post-quantum end-to-end encryption for Zoom Meetings on 21 May 2024, using
  Kyber 768. https://news.zoom.com/post-quantum-e2ee/
- **iMessage** PQ3 and **Signal** PQXDH plus its post-quantum ratchet cover chat.
  https://security.apple.com/blog/imessage-pq3/ and https://signal.org/blog/spqr/
- **Signal calls**: RingRTC 2.78.2 (commit b1993c2) derives one-to-one call keys from X25519 alone
  (src/rust/src/core/connection.rs, about line 2411). But it hands those public keys to the
  Signal app as an opaque field of a calling message, and Signal messages are post-quantum
  protected. So a recorder may have nothing to attack. "Signal calls are not quantum-safe" is
  therefore not a claim we can make. How the app sends that field was not traced.
- **Matrix**: vodozemac main has no post-quantum code; its `poljar/pq` branch is unmerged.
  A team at Brazil's msg gov presented a post-quantum vodozemac extension on 22 October 2026.
  https://cfp.2026.matrix.org/matrix-conference-2026/talk/TZ8ZYX/
- **SimpleX** has a post-quantum ratchet for chat; its calls were not checked.

- **Linphone**, open source and self-hosted with Flexisip, has had post-quantum calls (Kyber in ZRTP)
  since February 2023. Its pages don't say that its messages are post-quantum.
  https://www.linphone.org/en/?p=14723

Searched again on the evening of 23 December 2026. So "first that people can host themselves" doesn't
hold for calls either. What may hold: **the first Matrix app with post-quantum key exchange for both
chat and calls.** No released Matrix app doing both was found. Say "first Matrix app that we know of",
and search once more on the day of the launch.
