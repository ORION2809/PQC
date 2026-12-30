#!/usr/bin/env bash
# check-matrix-server.sh
# What could someone read who takes a whole copy of this Synapse server?
# Looks for one made-up word in the database and in the stored files, and
# lists the rooms that aren't encrypted. It only reads, writes no file and
# sends nothing anywhere. How to use it, and what the result means:
# https://orion2809.github.io/PQC/check-what-your-matrix-server-can-read/
#
#   sudo bash check-matrix-server.sh WORD [database] [media folder]
#
# From the Nacre Chat project, Apache License 2.0. Read it before you run it.
set -euo pipefail

word=${1:-}
db=${2:-synapse}
media=${3:-}
# Where the files are: the usual place of the Debian and Ubuntu package, or that of a Nacre Chat server.
if [ -z "$media" ]; then
  media=/var/lib/matrix-synapse/media
  [ -d "$media" ] || [ ! -d /var/lib/synapse/media ] || media=/var/lib/synapse/media
fi

if [ "${#word}" -lt 8 ]; then
  echo "Give a made-up word of 8 letters or more, the one that you sent in the test:"
  echo "  sudo bash $0 canary-7f3k"
  exit 2
fi

# As root we ask the database as its own admin. Set PGUSER, PGHOST or PGPORT
# to use another account or place.
if [ "$(id -u)" = 0 ] && [ -z "${PGUSER:-}" ]; then
  pg() { (cd / && sudo -u postgres "$@"); }
else
  pg() { "$@"; }
fi
ask() { pg psql -X -A -t -F '  ' -d "$db" -c "$1"; }

ask 'SELECT 1' > /dev/null || { echo "I can't open the database \"$db\"."; exit 1; }

echo "1. The word \"$word\" in the database \"$db\""
pg pg_dump "$db" | W="$word" awk '
  /^COPY / { table = $2 }
  index($0, ENVIRON["W"]) { n[table]++; all++ }
  END {
    for (t in n) printf "   %6d  %s\n", n[t], t
    if (!all) print "   not found"
  }'

echo
echo "2. The word in the files under $media"
if [ -d "$media" ]; then
  hits=$(grep -rlaF -- "$word" "$media" || true)
  if [ -n "$hits" ]; then echo "$hits" | sed 's/^/   /'; else echo "   not found"; fi
else
  echo "   There is no such folder. It's media_store_path in homeserver.yaml."
fi

echo
echo "3. Rooms without encryption, with the readable messages in each"
open=$(ask "
  SELECT lpad(count(e.event_id)::text, 9), r.room_id, coalesce(max(s.name), '(no name)')
  FROM rooms r
  LEFT JOIN room_stats_state s ON s.room_id = r.room_id
  LEFT JOIN events e ON e.room_id = r.room_id AND e.type = 'm.room.message'
  WHERE NOT EXISTS (
    SELECT 1 FROM current_state_events c
    WHERE c.room_id = r.room_id AND c.type = 'm.room.encryption')
  GROUP BY r.room_id
  ORDER BY count(e.event_id) DESC")
if [ -n "$open" ]; then echo "$open"; else echo "   none"; fi

echo
echo "4. What kinds of messages the server holds"
ask "
  SELECT lpad(count(*)::text, 9), type
  FROM events WHERE state_key IS NULL
  GROUP BY type ORDER BY count(*) DESC"
echo "   m.room.message can be read here, m.room.encrypted can't."
