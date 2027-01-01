#!/bin/bash
# Turns a fresh Ubuntu machine into a Nacre server: accounts, chats, files and calls.
# nacre-update runs it for each version, the first one included. It keeps the name, the secrets and
# the data, puts everything else in place, and leaves alone what didn't change, so that calls go on.
#
# Needs a public address with these ports open: TCP 80, 443, 7881 and UDP 3478, 7882.
# NACRE_LETSENCRYPT_TERMS=yes says that you accept the terms of Let's Encrypt, who sign the
# certificate for https: https://letsencrypt.org/repository/
# Every secret is made here and stays here, in /etc/nacre and in Synapse's own folder.
#
# `install.sh get` only fetches and builds what this version needs, and changes nothing that runs.
# `install.sh put` does the rest, without the network. Without a word it does both.
set -Eeuo pipefail
only=${1:-}
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
# Python looks for its own parts in the folder where it's started, and that could be anyone's.
cd /
export DEBIAN_FRONTEND=noninteractive
umask 022
say() { echo "nacre: $*"; }
# Until "Programs" a failure says nothing about this version: no network, a full disk, or another
# program that installs something. nacre-update knows that by the 75 and tries again later.
trap 'say "Stopped at line $LINENO. Everything so far is in what it said above"; exit 75' ERR

livekit=1.14.1
declare -A livekit_sum=(
  [amd64]=29343c0fec9fd0ef87e68fd339eb7aae4b8c9c22217db7b5695bb0290f91eb54
  [arm64]=b1c0e69aee187f43b31bf819abd269458a1d592cea10a6b2e7b839739740d21b
)

caddy=2.11.9
declare -A caddy_sum=(
  [amd64]=0e85544340290a16ce4bfb76fe7d65e9de1bf3a6e67f5ccfff30b30d27ea4c73e078077b7bf3e58ae60b6b12e44327705287059c775bca5782e8ee85ea7edd75
  [arm64]=9e5e76d7888542924de2c25353ae87c5f77e2a22c5b1198633cae13688922282e05383d142599205c88d8d80eee5e967d291214d7abce4835329a191b20dd6e0
)

needs=${NACRE_ROOM:-1500}
if [ "$(df --output=avail -m /var | tail -1)" -lt "$needs" ]; then
  say "There's too little room on the disk. It needs $needs MB"
  exit 75
fi
if [ ! -s /etc/letsencrypt/live/nacre/fullchain.pem ] && [ "${NACRE_LETSENCRYPT_TERMS:-}" != yes ]; then
  say "Let's Encrypt signs the certificate, and needs your yes to its terms first: https://letsencrypt.org/repository/"
  say "To accept them, put this line into /etc/nacre/answers: NACRE_LETSENCRYPT_TERMS=yes"
  exit 75
fi

if [ "$only" != put ]; then
  say "Programs from Ubuntu"
  # If the machine went off in the middle the last time. apt does nothing before that.
  # And it doesn't wait for whoever else is at it just now.
  for _ in $(seq 30); do
    [ -n "$(dpkg --audit)" ] || break
    ! DEBIAN_FRONTEND=noninteractive dpkg --force-confold --configure -a || break
    sleep 10
  done
  # The next Ubuntu brings another Python, and Synapse's parts here are for this one. So nobody is offered it.
  [ ! -f /etc/update-manager/release-upgrades ] || sed -i 's/^Prompt=.*/Prompt=never/' /etc/update-manager/release-upgrades
  apt-get -o DPkg::Lock::Timeout=600 update -q
  apt-get -o DPkg::Lock::Timeout=600 install -yq --no-install-recommends \
    git ca-certificates curl openssl iptables python3-venv python3-yaml postgresql nginx-light libnginx-mod-stream \
    certbot unattended-upgrades gcc libc6-dev cmake "$(apt-cache pkgnames cargo-1. | grep -xE 'cargo-1\.[0-9]+' | sort -V | tail -1 | grep . || echo cargo)"
fi

say "Memory"
memory=$(awk '/^MemTotal/ {print int($2 / 1024)}' /proc/meminfo)
# Oracle's small machine has 1 GB. Building the ticket program, and Synapse next to PostgreSQL, need
# more now and then, so a machine under 4 GB gets a swap file. The big one doesn't need it.
# On a small disk it takes what can be spared, and never so much that nothing else fits.
if [ "$memory" -lt 4096 ] && [ ! -s /swapfile ]; then
  # More than the next update asks for, or none would ever come.
  swap=$(($(df --output=avail -m / | tail -1) - ${NACRE_ROOM:-1500} - 1000))
  [ "$swap" -le 4096 ] || swap=4096
  if [ "$swap" -ge 512 ]; then
    rm -f /swapfile.part
    fallocate -l "${swap}M" /swapfile.part
    chmod 600 /swapfile.part
    mkswap -q /swapfile.part
    mv /swapfile.part /swapfile
    grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
  fi
fi
if [ -s /swapfile ] && ! grep -q '^/swapfile ' /proc/swaps; then
  # Not in every container, and not on every kind of disk.
  swapon /swapfile || say "It goes on without a swap file, and can run out of memory"
fi

say "Its name"
install -d -m 755 /etc/nacre
# Whoever sets up another machine after a break-in takes the names along, and only those.
if [ ! -s /etc/nacre/name ] || [ ! -s /etc/nacre/turn-name ] || [ ! -s /etc/nacre/ip ]; then
  # From the outside, since the machine itself often only knows its inner address.
  ip=${NACRE_IP:-$(curl -fsS4 --retry 5 https://checkip.amazonaws.com)}
  [[ $ip =~ ^[0-9]+(\.[0-9]+){3}$ ]] || { say "It needs a public IPv4 address. With NACRE_IP= you can name it"; exit 1; }
  echo "$ip" > /etc/nacre/ip
  # sslip.io answers with the address that stands in the name, so nobody has to buy a name for a test.
  # People's addresses end with it, so it can never change.
  [ -s /etc/nacre/name ] || echo "${NACRE_NAME:-${ip//./-}.sslip.io}" > /etc/nacre/name
  [ -s /etc/nacre/turn-name ] || echo "${NACRE_TURN_NAME:-turn-${ip//./-}.sslip.io}" > /etc/nacre/turn-name
fi
# The machine can move, its name can't. Calls look for it at this address.
if [ -n "${NACRE_IP:-}" ] && [ "$only" != get ]; then
  [[ $NACRE_IP =~ ^[0-9]+(\.[0-9]+){3}$ ]]
  echo "$NACRE_IP" > /etc/nacre/ip
fi
# Until there's a certificate nobody has used the name for the calls. So a mistyped one can be corrected.
if [ -n "${NACRE_TURN_NAME:-}" ] && [ "$only" != get ] && [ ! -s /etc/letsencrypt/live/nacre/fullchain.pem ]; then
  echo "$NACRE_TURN_NAME" > /etc/nacre/turn-name
fi
name=$(< /etc/nacre/name) turn=$(< /etc/nacre/turn-name) ip=$(< /etc/nacre/ip)
[ "$name" != "$turn" ] || { say "Calls need a name of their own: NACRE_TURN_NAME is the same as NACRE_NAME"; exit 1; }
say "$name"

say "Users and secrets"
for who in synapse livekit caddy nacre-ticket nacre-build; do
  id "$who" > /dev/null 2>&1 || useradd --system --user-group --create-home --home-dir "/var/lib/$who" --shell /usr/sbin/nologin "$who"
done
chmod 750 /var/lib/{synapse,livekit,caddy,nacre-ticket}
secret() { [ -s "/etc/nacre/$1" ] || (umask 077; openssl rand -hex 32 > "/etc/nacre/$1"); }
for one in macaroon-secret form-secret livekit-secret; do secret "$one"; done
if [ ! -s /etc/nacre/signing-key ]; then
  # One after the other, so that this ends here if one of them fails.
  number=$(openssl rand -hex 2)
  key=$(openssl rand -base64 32)
  (umask 077; echo "ed25519 a_$number ${key%=}" > /etc/nacre/signing-key)
fi

# What this version needs waits here until "Programs" below, and stays for the way back to it.
programs=$repo/programs
mkdir -p "$programs"

say "Synapse"
# Without its own pip it was broken off in the middle.
/opt/synapse/bin/python -m pip --version > /dev/null 2>&1 || python3 -m venv --clear /opt/synapse
pip() { /opt/synapse/bin/pip "$1" -q --disable-pip-version-check --require-hashes --only-binary :all: -r "$here/requirements.txt" "${@:2}"; }
if [ ! -d "$programs/synapse" ]; then
  rm -rf "$programs/synapse.part"
  pip download -d "$programs/synapse.part"
  mv "$programs/synapse.part" "$programs/synapse"
fi

arch=$(dpkg --print-architecture)
# fetch ADDRESS PROGRAM CHECK SUM: takes one program out of an archive, once the sum is right.
fetch() {
  local part
  part=$(mktemp -d)
  curl -fsSL --retry 5 -o "$part/archive" "$1"
  echo "$4  $part/archive" | "$3" -c --quiet
  tar xzf "$part/archive" -C "$part" "$2"
  install -m 755 "$part/$2" "$programs/$2.part"
  mv "$programs/$2.part" "$programs/$2"
  rm -r "$part"
}
# have PROGRAM VERSION WORDS...: is it here already, in this version, or does the machine run it?
have() {
  [ -x "$programs/$1" ] && return
  "/usr/local/bin/$1" "${@:3}" 2> /dev/null | grep -qF "$2" && cp "/usr/local/bin/$1" "$programs/$1"
}
say "LiveKit"
have livekit-server "$livekit" --version ||
  fetch "https://github.com/livekit/livekit/releases/download/v$livekit/livekit_${livekit}_linux_$arch.tar.gz" \
    livekit-server sha256sum "${livekit_sum[$arch]}"
say "Caddy"
# Not the one from Ubuntu: https needs ML-KEM, which older ones don't have.
have caddy "v$caddy " version ||
  fetch "https://github.com/caddyserver/caddy/releases/download/v$caddy/caddy_${caddy}_linux_$arch.tar.gz" \
    caddy sha512sum "${caddy_sum[$arch]}"

# Everything in LIST has to be what the repository's list says, down to the check sums.
named() {
  python3 - "$repo/app/Cargo.lock" "$1" <<'PY'
import sys, tomllib
named, used = ({(one["name"], one["version"], one.get("checksum")) for one in tomllib.load(open(file, "rb"))["package"]} for file in sys.argv[1:])
sys.exit(f"Not in app/Cargo.lock: {sorted(map(str, used - named))}" if used - named else 0)
PY
}
if [ ! -x "$programs/nacre-call-token" ]; then
  cargo=$(ls /usr/bin/cargo-1.[0-9]* 2> /dev/null | sort -V | tail -1 || true)
  made_of=$("${cargo:-cargo}" --version; cd "$repo/app"; find call-token Cargo.toml -type f | sort | xargs sha256sum)
  # An earlier version has built the same one here, from the same libraries.
  for one in /var/lib/nacre/releases/*/programs; do
    if [ "$(cat "$one/nacre-call-token.made-of" 2> /dev/null)" = "$made_of" ] && named "$one/nacre-call-token.lock" 2> /dev/null; then
      cp "$one/nacre-call-token.made-of" "$one/nacre-call-token.lock" "$programs/"
      cp "$one/nacre-call-token" "$programs/nacre-call-token.part"
      mv "$programs/nacre-call-token.part" "$programs/nacre-call-token"
      break
    fi
  done
fi
if [ ! -x "$programs/nacre-call-token" ]; then
  say "The ticket service, built from this repository"
  # Each time in a new folder: what a library of an older version left there would run in this one too.
  # Nothing of the user that builds goes on running before or after it.
  end_builds() {
    pkill -KILL -u nacre-build || true
    crontab -r -u nacre-build 2> /dev/null || true
    find /var/lib/nacre-build -mindepth 1 -delete
  }
  chown root: /var/lib/nacre-build
  chmod 755 /var/lib/nacre-build
  end_builds
  build=/var/lib/nacre-build/src
  mkdir "$build"
  cp -r "$repo/app/call-token" "$repo/app/Cargo.toml" "$repo/app/Cargo.lock" "$build/"
  # Only this one member, so that the build doesn't need the rest of the app.
  # The library that the app uses in a version of its own isn't here either.
  sed -i -E -e 's/^members = .*/members = ["call-token"]/' -e '/^\[patch\./,/^$/d' "$build/Cargo.toml"
  install -d -o nacre-build -g nacre-build /var/lib/nacre-build/home
  chown -R nacre-build: "$build"
  as_builder() { runuser -u nacre-build -- "$@"; }
  in_build() {
    (cd "$build" && as_builder env HOME=/var/lib/nacre-build/home \
      ${cargo:+RUSTC=${cargo/cargo/rustc}} ${CARGO_HTTP_CAINFO:+CARGO_HTTP_CAINFO=$CARGO_HTTP_CAINFO} ${HTTPS_PROXY:+HTTPS_PROXY=$HTTPS_PROXY} \
      "${cargo:-cargo}" "$@")
  }
  # For one member cargo makes the list of libraries shorter. The builder could put a link there to a
  # file that only root may read, so it's the one that reads for us.
  in_build fetch -q
  as_builder cat "$build/Cargo.lock" > "$programs/nacre-call-token.lock"
  named "$programs/nacre-call-token.lock"
  in_build build -q --locked --release -p nacre-call-token
  as_builder cat "$build/target/release/nacre-call-token" > "$programs/nacre-call-token.part"
  end_builds
  echo "$made_of" > "$programs/nacre-call-token.made-of"
  chmod 755 "$programs/nacre-call-token.part"
  mv "$programs/nacre-call-token.part" "$programs/nacre-call-token"
fi
[ "$only" != get ] || exit 0

trap 'say "Stopped at line $LINENO. Everything so far is in what it said above"' ERR
say "Programs"
pip install --no-index --find-links "$programs/synapse"
for one in livekit-server caddy nacre-call-token; do
  cmp -s "$programs/$one" "/usr/local/bin/$one" || install -m 755 "$programs/$one" /usr/local/bin/
done

say "Database"
version=$(ls /etc/postgresql | sort -V | tail -1)
# A quarter of the memory, as PostgreSQL's manual suggests for a machine that is mostly a database;
# an eighth on a small machine, where Synapse needs the rest.
buffers=$((memory / 4))
[ "$memory" -ge 2048 ] || buffers=$((memory / 8))
conf=/etc/postgresql/$version/main/conf.d/nacre.conf
# These folders are the database's own, so root writes nothing there: a link in them could lead anywhere.
as_postgres() { runuser -u postgres -- "$@"; }
as_postgres rm -f "$conf.part"
as_postgres tee "$conf.part" > /dev/null <<CONF
listen_addresses = ''
shared_buffers = ${buffers}MB
effective_cache_size = $((memory / 2))MB
# With the statement that failed, its values would stay in the log for weeks.
log_min_error_statement = panic
log_error_verbosity = terse
CONF
systemctl enable -q postgresql
if ! as_postgres cmp -s "$conf.part" "$conf"; then
  as_postgres mv -f "$conf.part" "$conf"
  systemctl restart postgresql
  # What was written before that.
  as_postgres rm -f /var/log/postgresql/*.log.*
  as_postgres truncate -c -s 0 /var/log/postgresql/*.log
fi
as_postgres rm -f "$conf.part"
systemctl start postgresql
sql() { runuser -u postgres -- psql -qAt -v ON_ERROR_STOP=1 "$@"; }
for _ in $(seq 30); do sql -c 'select 1' > /dev/null 2>&1 && break; sleep 1; done
# No password: PostgreSQL knows the system user at the other end of its socket.
[ "$(sql -c "select 1 from pg_roles where rolname = 'synapse'")" ] || sql -c 'create role synapse login'
# What a break-in set for it would outlast every database.
sql -c 'alter role synapse reset all'
if [ ! "$(sql -c "select 1 from pg_database where datname = 'synapse'")" ]; then
  # An empty one would look like a server that lost everyone, and the nightly copies would become empty too.
  if [ -s /var/lib/nacre/version ]; then
    say "The database is gone. sudo nacre-restore brings back the newest copy"
    false
  fi
  sql -c "create database synapse owner synapse encoding 'UTF8' locale 'C' template template0"
  # If there was a server of this name before, its apps would take it for a removal and delete their chats.
  install -d /var/www/nacre/about
  [ -e /var/www/nacre/about/restored ] || date +%s%3N > /var/www/nacre/about/restored
fi
# The same for what was set for this one.
sql -c 'alter database synapse reset all' -c 'alter database synapse connection limit -1'

say "Settings"
# Before the settings that name it.
install -d /etc/nacre/synapse
install -m 644 "$here/nacre_events.py" /etc/nacre/synapse/
python3 "$here/settings.py" "$name" "$turn" "$ip" "$memory"
install -m 755 "$here/nacre-invite" "$here/nacre-network" "$here/nacre-copy" "$here/nacre-backup" "$here/nacre-restore" \
  "$here/nacre-check" "$here/nacre-update" "$here/nacre-forget" "$here/nacre-guard" \
  "$here/nacre-person" /usr/local/bin/
install -m 644 "$here"/units/* /etc/systemd/system/
nginx_goes=reload-or-restart
cmp -s "$here/nginx-service.conf" /etc/systemd/system/nginx.service.d/nacre.conf || nginx_goes=restart
install -D -m 644 "$here/nginx-service.conf" /etc/systemd/system/nginx.service.d/nacre.conf
if ! cmp -s "$here/journald.conf" /etc/systemd/journald.conf.d/nacre.conf; then
  install -D -m 644 "$here/journald.conf" /etc/systemd/journald.conf.d/nacre.conf
  systemctl restart systemd-journald
fi
# From the start of the machine on, before anyone else can make this file. Only root may open it.
echo 'f /run/nacre-update.lock 0600 root root -' > /etc/tmpfiles.d/nacre.conf
systemd-tmpfiles --create nacre.conf
systemctl daemon-reload
systemctl restart nacre-network

say "Certificate"
install -d /var/www/nacre /etc/letsencrypt/renewal-hooks/deploy
install -m 755 "$here/nacre-certificate" /etc/letsencrypt/renewal-hooks/deploy/
# Whoever corrects a name at the setup needs another one.
fits_the_names() {
  local one
  [ -s /etc/letsencrypt/live/nacre/fullchain.pem ] || return 1
  for one in "$name" "$turn"; do
    [[ $(openssl x509 -noout -checkhost "$one" -in /etc/letsencrypt/live/nacre/fullchain.pem) = *'does match'* ]] || return 1
  done
}
if ! fits_the_names; then
  systemctl stop caddy nginx
  # Their terms were accepted above. No mail address goes to them.
  certbot certonly -n --standalone --agree-tos --register-unsafely-without-email --key-type ecdsa \
    ${NACRE_ACME_SERVER:+--server "$NACRE_ACME_SERVER"} \
    --cert-name nacre --renew-with-new-domains -d "$name" -d "$turn"
  # Where the ones before this one went, see below.
  sed -i '/^webroot_path/d; /^\[\[webroot_map\]\]/,$d' /etc/letsencrypt/renewal/nacre.conf
fi
# Also when the machine went off before it got here the first time, or no renewal would ever work.
if ! grep -q '^authenticator = webroot' /etc/letsencrypt/renewal/nacre.conf; then
  # Later ones go through Caddy, so that nothing has to stop.
  sed -i 's/^authenticator = .*/authenticator = webroot/' /etc/letsencrypt/renewal/nacre.conf
  printf 'webroot_path = /var/www/nacre,\n[[webroot_map]]\n%s = /var/www/nacre\n%s = /var/www/nacre\n' "$name" "$turn" >> /etc/letsencrypt/renewal/nacre.conf
fi
/etc/letsencrypt/renewal-hooks/deploy/nacre-certificate

say "Start"
install -d /var/www/nacre/about
echo "${NACRE_KEEP_DAYS:-30}" > /var/www/nacre/about/keep
nginx -t -q
runuser -u caddy -- /usr/local/bin/caddy validate --config /etc/nacre/Caddyfile --adapter caddyfile > /dev/null 2>&1
systemctl enable -q nginx caddy synapse livekit nacre-ticket nacre-network \
  nacre-guard.timer nacre-backup.timer nacre-forget.timer nacre-update.timer
install -d -m 700 /var/lib/nacre/runs
# turn HOW SERVICE FILES...: restarts or reloads it if one of these files isn't the one it runs with.
turn() {
  local how=$1 what=$2 now
  shift 2
  now=$({ cat "$@"; systemctl cat "$what"; } | sha256sum)
  if [ "$now" != "$(cat "/var/lib/nacre/runs/$what" 2> /dev/null)" ] || ! systemctl is-active -q "$what"; then
    rm -f "/var/lib/nacre/runs/$what"
    systemctl reset-failed -q "$what" || true
    systemctl "$how" "$what"
    echo "$now" > "/var/lib/nacre/runs/$what"
  fi
}
# Whose chats run, for nacre-update: from here on the database can be this version's.
rm -f /var/lib/nacre/chats
turn restart synapse "$here/requirements.txt" /etc/nacre/synapse/*
echo "${NACRE_VERSION:-by hand}" > /var/lib/nacre/chats
turn restart livekit /usr/local/bin/livekit-server /etc/nacre/livekit.yaml
turn restart nacre-ticket /usr/local/bin/nacre-call-token /etc/nacre/ticket.env
# The process that has run since before nginx got its corner keeps what it may do through every reload.
grep -qs '^NoNewPrivs:[[:space:]]*1' "/proc/$(cat /run/nginx.pid 2> /dev/null)/status" || nginx_goes=restart
turn "$nginx_goes" nginx /etc/nginx/nginx.conf
# nginx can refuse new settings that its own test takes, and goes on with the old ones. Its youngest
# process is as old as its last settings then.
heeds() {
  local since youngest
  for _ in $(seq 10); do
    since=$(($(date +%s) - $(stat -c %Y /var/lib/nacre/runs/nginx)))
    youngest=$(ps -o etimes= --ppid "$(cat /run/nginx.pid)" | sort -n | head -1)
    [ "${youngest:-999999999}" -gt $((since + 5)) ] || return 0
    sleep 1
  done
  return 1
}
heeds || systemctl restart nginx
turn restart caddy /usr/local/bin/caddy /etc/nacre/Caddyfile
systemctl start nacre-guard.timer nacre-backup.timer nacre-forget.timer nacre-update.timer
nacre-check
echo "${NACRE_VERSION:-by hand}" > /var/www/nacre/about/version
say "Ready. In the app, enter $name as the server. 'sudo nacre-invite' makes an invite code."
