# Test users

Twelve made-up people use the real interface and the real engine against a private server, for as long
as you let them. They type fast, change their minds, lose the connection, get their app killed and call
each other. Every few minutes everyone stops, and the checks compare what each device shows with what
the server holds and with what each person did. The scripted test in `tests/ui` says that things work
when they're used as planned. This looks for the rest.

| File | What it does |
|---|---|
| `people.mjs` | Who they are, their devices and habits |
| `moves.mjs` | Everything they can do |
| `stack.mjs` | The private servers, and for every device an engine and a line of its own that can go bad |
| `shim.c` | A wrong clock or a full disk for one process |
| `gadget.mjs` | One device: a window, and what the interface asks the engine |
| `book.mjs`, `checks.mjs` | What should be true, and whether it is |
| `run.mjs` | A round |
| `bugs.mjs` | Every bug that was found, in a few steps. The fixed ones have to stay away |

## Start a round

Needs what `tests/servers.sh` needs, and a C compiler.

```sh
(cd app/ui && npm ci && npx vite build)
(cd app && cargo build --locked -p nacre-bridge -p nacre-call-token)
cc -shared -fPIC -O2 -o /tmp/shim.so tests/users/shim.c -ldl
export NACRE_BIN=$PWD/app/target/debug PYTHON=<python with matrix-synapse> LIVEKIT=<livekit-server> NACRE_SHIM_LIB=/tmp/shim.so
xvfb-run -a -s "-screen 0 1600x1200x24" node tests/users/run.mjs --out /tmp/round --seed 7 --minutes 20
xvfb-run -a -s "-screen 0 1600x1200x24" node tests/users/bugs.mjs --out /tmp/bugs
```

The same seed gives the same people the same dice, but computers are never equally fast, so a round
isn't the same twice. `log.jsonl` holds every single action; `--replay <folder>/log.jsonl` plays them
again at the same moments. The real proof of a bug is its few steps in `bugs.mjs`.

What could help someone to attack is written to `<out>/private` only, and never printed: this
repository and its logs are public.
