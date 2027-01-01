#!/bin/bash
# Makes everything on the test machine 31 days older, and then looks for what's left of it: in the
# database, in the folder with files, and in PostgreSQL's own files on the disk.
# Runs after the whole test, on the clean machine of .github/workflows/server.yml.
set -euo pipefail
cd /
sql() { runuser -u synapse -- psql -qAtX -v ON_ERROR_STOP=1 -d synapse "$@"; }
is() { [ "$1" = "$2" ] || { echo "FAIL $3: $1 instead of $2"; exit 1; }; echo "ok   $3"; }
readable="from events join event_json using (event_id) where type = 'm.room.encrypted' and json not like '%\"content\":{}%'"
files=/var/lib/synapse/media/local_content
kinds="('org.matrix.msc3401.call.member', 'm.room.name', 'm.room.topic', 'm.room.avatar')"
former="from events e where type in $kinds and state_key is not null and not exists (select 1 from current_state_events c where c.event_id = e.event_id)"

echo "Before: $(sql -c "select count(*) $readable") encrypted messages, $(find $files -type f | wc -l) files, $(sql -c 'select count(*) from device_inbox') waiting for a device"
samples=$(mktemp)
sql -c "select substr(json::json->'content'->>'ciphertext', 40, 60) $readable limit 200" | grep . > "$samples"
sql -c "select substr(message_json, 200, 60) from device_inbox where length(message_json) >= 260 limit 100" >> "$samples"
# server_limits.py fills its requests up with one letter, and that stands in other tables too, where it may stay.
sed -i -E '/(.)\1{19}/d' "$samples"
is "$([ "$(wc -l < "$samples")" -ge 50 ] && echo yes)" yes "there are words to look for"
is "$(find $files -type f | grep -q . && echo yes)" yes "there are files to forget"
is "$(sql -c "select count(*) > 0 $former and type like '%call.member'")" t "there are calls to forget"

age=$((31 * 86400000))
systemctl stop synapse
sql <<SQL
update events set received_ts = received_ts - $age, origin_server_ts = origin_server_ts - $age;
update local_media_repository set created_ts = created_ts - $age;
update devices set last_seen = last_seen - $age;
update user_daily_visits set timestamp = timestamp - $age;
update scheduled_tasks set timestamp = timestamp - $age;
update open_id_tokens set ts_valid_until_ms = ts_valid_until_ms - $age;
create table if not exists nacre_nights (ts bigint primary key, stream_id bigint not null);
-- The key of a message can have been sent a day before it. This much stays, and what is a day older goes.
insert into nacre_nights select (extract(epoch from now()) * 1000)::bigint - $age - 86400000, max(stream_id) from device_inbox having count(*) > 0;
SQL
# Every few seconds here, every six hours on the real one.
sed -i 's/interval: 6h/interval: 5s/' /etc/nacre/synapse/homeserver.yaml
grep -q 'interval: 5s' /etc/nacre/synapse/homeserver.yaml
systemctl start synapse
for _ in $(seq 60); do
  sleep 5
  [ "$(sql -c "select count(*) from (select events.room_id $readable group by 1 having count(*) > 1) r")" = 0 ] && break
done
# Synapse lets go of its lists of old moments ten minutes after that, and looks once a minute. The chats
# that everyone has deleted go in that time, too.
for _ in $(seq 30); do
  sql -c "update state_groups_pending_deletion set insertion_ts = insertion_ts - $age"
  [ "$(sql -c "select count(*) $former and exists (select 1 from state_groups_state s where s.event_id = e.event_id)")" = 0 ] &&
    [ "$(sql -c "select count(*) from scheduled_tasks where status in ('scheduled', 'active')")" = 0 ] && break
  sleep 5
done
# Somebody still reads what was there before, as Synapse does now and then.
(echo "begin isolation level repeatable read; select count(*) from device_inbox;"; sleep 15; echo "commit;") | sql > /dev/null &
sleep 1
systemctl start nacre-forget
journalctl -u nacre-forget --no-pager -o cat | grep nacre-forget: | tail -1

# Synapse looks for old files once an hour. This asks for the same thing now.
name=$(< /etc/nacre/name)
ask() { curl -fsS "${@:2}" "http://127.0.0.1:8008/$1"; }
form() { echo "{\"username\":\"keeper\",\"password\":\"a long pass phrase\",\"auth\":{\"type\":\"$1\",\"session\":\"$2\"${3:+,\"token\":\"$3\"}}}"; }
session=$(curl -sS -XPOST -d '{}' http://127.0.0.1:8008/_matrix/client/v3/register | python3 -c 'import json,sys;print(json.load(sys.stdin)["session"])')
curl -sS -o /dev/null -XPOST -d "$(form m.login.registration_token "$session" "$(nacre-invite)")" http://127.0.0.1:8008/_matrix/client/v3/register
token=$(ask _matrix/client/v3/register -XPOST -d "$(form m.login.dummy "$session")" | python3 -c 'import json,sys;print(json.load(sys.stdin)["access_token"])')
sql -c "update users set admin = 1 where name = '@keeper:$name'"
ask "_synapse/admin/v1/media/delete?before_ts=$(($(date +%s%3N) - 30 * 86400000))&keep_profiles=true" -XPOST -d '{}' -H "authorization: Bearer $token" | cut -c1-80; echo

is "$(sql -c "select count(*) $readable")" 0 "no message is left, not even the last of a chat"
is "$(sql -c 'select count(*) from device_inbox')" 0 "nothing waits for a device any more"
is "$(sql -c 'select count(*) from open_id_tokens')" 0 "nothing says who asked for a call when"
# Which ones, and what may keep them. A chat that everyone has deleted goes a day after that, as a whole.
sql -F ' ' -c "select 'still there:', type, room_id, state_key, 'depth', depth, 'of', (select max(depth) from events x where x.room_id = e.room_id), case when outlier then 'outlier' end, case when exists (select 1 from event_forward_extremities f where f.event_id = e.event_id) then 'at the end' end, 'in lists', (select count(*) from state_groups_state s where s.event_id = e.event_id) $former"
is "$(sql -c "select count(*) $former")" 0 "nothing says who was in a call before the last one, or what a chat was called before"
is "$(sql -c "select count(*) from current_state_delta_stream d where type in $kinds and event_id is not null and not exists (select 1 from events e where e.event_id = d.event_id)")" 0 "and no other list names them"
is "$(sql -c 'select count(*) from current_state_delta_stream d where not exists (select 1 from rooms r where r.room_id = d.room_id)')" 0 "a chat that everyone has deleted is in no list of changes"
is "$(sql -c 'select count(*) from devices where ip is not null and last_seen < (extract(epoch from now()) * 1000)::bigint - 7 * 86400000')" 0 "nothing says where a device was last"
is "$(sql -c 'select count(*) from user_daily_visits where timestamp < (extract(epoch from now()) * 1000)::bigint - 7 * 86400000')" 0 "nothing says on which days someone used it"
is "$(find $files -type f | wc -l)" "$(sql -c "select count(*) from local_media_repository m where exists (select 1 from profiles p where p.avatar_url like '%/' || m.media_id) or exists (select 1 from room_memberships r where r.avatar_url like '%/' || m.media_id) or exists (select 1 from room_stats_state r where r.avatar like '%/' || m.media_id)")" "only pictures of people and groups are left"
runuser -u postgres -- psql -qX -c checkpoint
for one in $(grep -raFlf "$samples" /var/lib/postgresql/*/main/base); do
  echo "     $one: $(sql -c "select coalesce(pg_filenode_relation(0, $(basename "$one" | cut -d. -f1))::regclass::text, 'of no table')")"
  echo "       it holds: $(grep -ahoFf "$samples" "$one" | sort -u | head -2 | tr '\n' ' ')"
done
is "$(grep -raFlf "$samples" /var/lib/postgresql/*/main/base | wc -l)" 0 "PostgreSQL's files on the disk don't hold them either"
echo "     in its log of changes, which it writes over by and by: $(grep -raFlf "$samples" /var/lib/postgresql/*/main/pg_wal | wc -l) files"
echo "Still there: $(sql -c 'select count(*) from users') accounts, $(sql -c 'select count(*) from rooms') chats with $(sql -c "select count(*) from current_state_events where type = 'm.room.member'") memberships, $(sql -c 'select count(*) from e2e_room_keys') sealed keys, $(sql -c 'select count(*) from receipts_linearized') read marks"

# What whoever runs the server can do for its people.
sign_in() { curl -sS -XPOST -d "{\"type\":\"m.login.password\",\"identifier\":{\"type\":\"m.id.user\",\"user\":\"leaver\"},\"password\":\"$1\"}" http://127.0.0.1:8008/_matrix/client/v3/login; }
who() { curl -s -o /dev/null -w '%{http_code}' -H "authorization: Bearer $1" http://127.0.0.1:8008/_matrix/client/v3/account/whoami; }
form() { echo "{\"username\":\"leaver\",\"password\":\"a long pass phrase\",\"auth\":{\"type\":\"$1\",\"session\":\"$2\"${3:+,\"token\":\"$3\"}}}"; }
session=$(curl -sS -XPOST -d '{}' http://127.0.0.1:8008/_matrix/client/v3/register | python3 -c 'import json,sys;print(json.load(sys.stdin)["session"])')
curl -sS -o /dev/null -XPOST -d "$(form m.login.registration_token "$session" "$(nacre-invite)")" http://127.0.0.1:8008/_matrix/client/v3/register
token=$(ask _matrix/client/v3/register -XPOST -d "$(form m.login.dummy "$session")" | python3 -c 'import json,sys;print(json.load(sys.stdin)["access_token"])')
is "$(nacre-person | grep -cxF "@leaver:$name")" 1 "nacre-person says who has an account"
new=$(nacre-person password leaver | head -1 | grep -oE '[a-z0-9-]{23}$')
is "$(sign_in 'a long pass phrase' | grep -c access_token || true) $(sign_in "$new" | grep -c access_token) $(who "$token")" "0 1 200" "someone who forgot their password gets a new one, and stays signed in"
echo nobody | nacre-person remove leaver && exit 1
is "$(who "$token")" 200 "nobody is removed by a slip"
nacre-person remove leaver --yes
is "$(sign_in "$new" | grep -c access_token || true) $(who "$token") $(nacre-person | grep -c leaver || true)" "0 401 0" "whoever has left is out"
is "$(sql -c "select (select count(*) from users where name like '%nacre-operator%') + (select count(*) from access_tokens where user_id like '%nacre-operator%')")" 0 "and no administrator stays behind"
nacre-check
