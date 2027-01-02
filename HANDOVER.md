# Where this project stands

Read `docs/DESIGN.md` first, then `docs/DECISIONS.md` and `docs/FEATURES.md`.
`docs/PRIVACY.md` says what servers can see, `SECURITY.md` how to report a weakness.

- `core/vodozemac` and `core/matrix-rust-sdk` are forks. `UPSTREAM.md` names the commits they start from.
- `app/engine` is the app without its interface: accounts, chats, keys, backup, call signalling.
- `app/ui` is the interface (React). `app/bridge` runs it in a browser for development and tests.
- `app/shell` puts both into one app for phones and computers (Tauri 2).
- `app/call-token` gives people who are signed in a ticket for the media server.
- `tests/servers.sh` starts all servers for a test. `tests/ui` walks through the whole app.
- `.github/workflows` does the same on an Android emulator and an iPhone simulator.
- `tests/` checks the whole against real servers.

## Run the checks

    # Encryption library, and its second implementation
    (cd core/vodozemac && cargo test --all-features)
    python3 core/vodozemac/contrib/check_olm_v3_vectors.py

    # Matrix encryption, with and without the post-quantum mode
    (cd core/matrix-rust-sdk && cargo test -p matrix-sdk-crypto --lib --features post-quantum)
    (cd core/matrix-rust-sdk && cargo test -p matrix-sdk-crypto --lib)

    # Live, against a local Synapse with open registration
    (cd app && NACRE_MUST_RUN=1 NACRE_TEST_SERVER=http://127.0.0.1:8008 NACRE_CALL_SERVICE=http://127.0.0.1:8090/_nacre/call/ticket cargo test -p nacre-engine)
    python3 tests/check_server_is_blind.py path/to/homeserver.db path/to/media_store

    # The whole app, see tests/ui/README.md
    tests/servers.sh /tmp/servers app/target/debug && source /tmp/servers/env
    node tests/ui/e2e.mjs out

The encryption is new and nobody outside has reviewed it. Don't rely on it before that.
