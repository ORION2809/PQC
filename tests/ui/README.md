# The interface test

Needs a local Synapse and LiveKit, the ticket service, Electron (`npm install` in `app/ui` downloads
it), and a display (`Xvfb` is enough).

```sh
tests/fresh_synapse.sh <server folder> <python with synapse>   # wipes that test server
livekit-server --config livekit.yaml
nacre-call-token                                                # see app/call-token
(cd app/ui && npx vite build)
NACRE_CALL_SERVICE=http://127.0.0.1:8090/_nacre/call/ticket nacre-bridge <profiles folder> app/ui/dist

NACRE_TEST_LIVEKIT_KEYS=key:secret NACRE_TEST_LIVEKIT_PID=<pid> node tests/ui/e2e.mjs out
python3 tests/ui/keep_evidence.py out
python3 tests/check_server_is_blind.py homeserver.db media_store mira
```

`ONLY=C9 node tests/ui/e2e.mjs out` runs the first steps and those for one item, `ONLY=V2,C7` those for two.
