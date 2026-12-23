# Decisions

The owner asked for no questions on this work, so each choice is logged here with its reason.

| # | Choice | Why |
|---|---|---|
| 1 | Post-quantum only; no chat with ordinary Matrix apps | A fallback is what a downgrade attack aims for |
| 2 | Hybrid X25519 with ML-KEM-1024 at setup and ML-KEM-768 per ratchet step | Safe if either holds; same split as Apple's PQ3 |
| 3 | Full KEM exchange at each step, not Signal's spread-out one | Much simpler to review; Olm messages are few. Costs about 3 KB each |
| 4 | `libcrux-ml-kem`, always its portable code | Best covered by machine proofs; ARM code is not. Slower, still well under a millisecond expected; to be measured |
| 5 | Version 3 lives in vodozemac next to versions 1 and 2, and in the SDK behind one feature | Upstream security fixes stay easy to merge, and upstream's own tests keep running |
| 6 | Classical key backup, QR sign-in and dehydrated devices off | Each leaves secrets wrapped to X25519 alone |
| 7 | Own backup format: symmetric AES-256 key kept in secret storage | Nothing for a quantum computer to break |
| 8 | Signatures stay Ed25519 for now | Forging needs a quantum computer at the time of the chat, not later. ML-DSA is the next step |
| 9 | One code base: Rust core, web interface in Tauri 2 | Runs on iPhone, Android and desktop, and can be tested here with real servers. Two native apps would double the work and the iPhone one can't be built here |
| 10 | Working name Nacre; names on the wire use `io.github.orion2809` | A namespace the owner controls. The name needs a trademark check before launch |
| 11 | Calls always go through LiveKit, two people included | One tested path, and callers don't learn each other's IP address |
