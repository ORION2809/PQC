#!/bin/sh
# Starts the local test server with an empty database.
# Usage: fresh_synapse.sh <folder with homeserver.yaml and extra.yaml> <python with Synapse installed>
set -eu
cd "$1"
python=$2
pkill -f "synapse.app.homeserver -c homeserver.yaml" || true
sleep 1
rm -f ./homeserver.db ./homeserver.db-shm ./homeserver.db-wal
rm -rf ./media_store
setsid nohup "$python" -m synapse.app.homeserver -c homeserver.yaml -c extra.yaml > run.log 2>&1 &
for _ in $(seq 60); do
    curl -sf http://127.0.0.1:8008/_matrix/client/versions > /dev/null && exit 0
    sleep 0.5
done
echo "Synapse didn't start; see $1/run.log" >&2
exit 1
