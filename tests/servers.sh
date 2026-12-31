#!/usr/bin/env bash
# Starts everything a test needs on this computer, with fresh and random keys:
# Synapse, LiveKit, the ticket service, the development bridge and one address
# for all of them. For tests only; nothing listens outside this computer.
#
#   tests/servers.sh <empty folder> <folder with nacre-bridge and nacre-call-token>
#
# An emulator reaches this computer at another address. NACRE_TEST_MEDIA_IP is the one that calls use.
#
# Needs python3 with matrix-synapse (or PYTHON), livekit-server, and node.
# Afterwards `source <folder>/env` gives the tests what they need.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1/logs" "$1/synapse" "$1/profiles"
dir=$(cd "$1" && pwd)
bin=$(cd "$2" && pwd)
python=${PYTHON:-python3}
name=pqc.localhost
key=test$(openssl rand -hex 6)
secret=$(openssl rand -hex 32)

start() {
    local what=$1
    shift
    nohup "$@" > "$dir/logs/$what.log" 2>&1 &
    echo $! > "$dir/$what.pid"
}
answers() {
    for _ in $(seq 120); do
        curl -sf "$1" > /dev/null && return
        sleep 0.5
    done
    echo "No answer from $1" >&2
    tail -n 30 "$dir"/logs/*.log >&2
    exit 1
}

cd "$dir/synapse"
"$python" -m synapse.app.homeserver --server-name $name --config-path homeserver.yaml \
    --generate-config --report-stats=no > /dev/null
# Some computers for tests have no IPv6.
[ -e /proc/net/if_inet6 ] || [ "$(uname)" != Linux ] || sed -i '/- ::1$/d' homeserver.yaml
PYTHONPATH="$repo/hosting/server" start synapse "$python" -m synapse.app.homeserver -c homeserver.yaml -c "$repo/tests/synapse-extra.yaml"

cat > "$dir/livekit.yaml" <<YAML
port: 7880
bind_addresses: ["127.0.0.1"]
rtc: {tcp_port: 7881, udp_port: 7882, node_ip: ${NACRE_TEST_MEDIA_IP:-127.0.0.1}, use_external_ip: false, enable_loopback_candidate: true}
keys: {$key: $secret}
# Off on a real server. The tests play one that means harm.
room: {enable_remote_unmute: true}
YAML
start livekit livekit-server --config "$dir/livekit.yaml"
MATRIX_SERVER_NAME=$name MATRIX_URL=http://127.0.0.1:8008 LIVEKIT_URL=${NACRE_TEST_LIVEKIT_URL:-ws://127.0.0.1:7880} \
    LIVEKIT_KEY=$key LIVEKIT_SECRET=$secret start tickets "$bin/nacre-call-token"
start front node "$repo/tests/ui/front.mjs"
# One process for everyone in the test. A Mac allows it only 256 open files otherwise.
ulimit -n 8192
NACRE_CALL_SERVICE=http://127.0.0.1:8090/_nacre/call/ticket \
    start bridge "$bin/nacre-bridge" "$dir/profiles" "$repo/app/ui/dist"

answers http://127.0.0.1:8018/_matrix/client/versions
answers http://127.0.0.1:8090/healthz
answers http://127.0.0.1:7880
answers http://127.0.0.1:4173/
cat > "$dir/env" <<ENV
export NACRE_TEST_LIVEKIT_KEYS=$key:$secret
export NACRE_TEST_LIVEKIT_PID=$(cat "$dir/livekit.pid")
export NACRE_BRIDGE_LOG=$dir/logs/bridge.log
ENV
echo "Everything runs. Logs are in $dir/logs."
