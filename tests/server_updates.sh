#!/bin/bash
# Tries what nacre-update does with a good version, one that didn't pass, an older one, two that
# break, and a machine that can't do it right now.
# Runs on the clean machine of .github/workflows/server.yml, against a copy of the repository there.
set -euo pipefail
# Here only this file looks for updates, not the timer.
mkdir -p /etc/systemd/system/nacre-update.timer.d
printf '[Timer]\nOnBootSec=\nOnUnitInactiveSec=\nOnActiveSec=1week\n' > /etc/systemd/system/nacre-update.timer.d/test.conf
systemctl daemon-reload
systemctl restart nacre-update.timer
while systemctl is-active -q nacre-update.service; do sleep 1; done
# What runs at night holds the same lock, and around three it can begin in the middle of this. An update would only go
# away then, and every step here wants to see what it does.
nacre-update() { flock -w 900 /run/nacre-update.lock true; command nacre-update "$@"; }
name=$(< /etc/nacre/name)
work=$(mktemp -d)
git clone -q -b deployment /srv/PQC "$work"
cd "$work"
git config user.name Test && git config user.email test@example.org

# change WORDS FILE SED: puts one change on the branch.
change() {
  sed -i "$3" "$2"
  git commit -qam "$1"
  git push -q origin deployment
  git rev-parse HEAD
}
version() { curl -fsS --resolve "$name:443:127.0.0.1" "https://$name/.well-known/nacre/version"; }
is() { [ "$1" = "$2" ] || { echo "FAIL $3: $1 instead of $2"; exit 1; }; echo "ok   $3"; }
main_pid() { systemctl show -p MainPID --value "$1"; }
# After a failure it waits before it tries the same version again. This lets that time pass.
soon() { awk '{ print $1, $2, 0 }' /var/lib/nacre/tries > /tmp/tries && mv /tmp/tries /var/lib/nacre/tries; }
refused() { nacre-update status | grep -cxF "Refused: $1" || true; }
code=$(nacre-invite 5 1)

first=$(version)
is "$first" "$(git rev-parse HEAD)" "the first setup came through the same way"
calls=$(main_pid livekit) chats=$(main_pid synapse)

next=$(change "A small change" hosting/server/Caddyfile 's/A Nacre server\. Open/A changed Nacre server. Open/')
nacre-update
is "$(version)" "$first" "a version that didn't pass stays outside"
echo "$next" >> /srv/passed
nacre-update
is "$(version)" "$next" "a version that passed gets in by itself"
curl -fsS --resolve "$name:443:127.0.0.1" "https://$name/" | grep -q changed
is "$(main_pid livekit) $(main_pid synapse)" "$calls $chats" "chats and calls went on meanwhile"

# nginx refuses that on the way, goes on as before, and says so only in its log.
way=$(main_pid nginx)
next=$(change "A limit counts by something else" hosting/server/nginx.conf 's/_zone \$from zone=names:/_zone "of $from" zone=names:/')
echo "$next" >> /srv/passed
nacre-update
is "$(version)" "$next" "a version with another kind of limit gets in"
[ "$(main_pid nginx)" != "$way" ] && echo "ok   and nginx goes by its settings"

git push -qf origin "$first:deployment"
nacre-update && exit 1
is "$(version)" "$next" "it doesn't go back to an older version by itself"
# Whoever calls it stands in a folder of somebody else.
else=$(mktemp -d)
echo 'open("/srv/ran", "w")' | tee "$else/json.py" "$else/tomllib.py" > "$else/sys.py"
(cd "$else" && nacre-update allow)
is "$(version)" "$first" "unless someone on the machine says so"
[ ! -e /srv/ran ] && echo "ok   and nothing in the folder where they stand is run"
git push -qf origin "$next:deployment"
nacre-update
is "$(version)" "$next" "and forward again"

# In the middle of the steps after a break-in, for example.
systemctl stop synapse
nacre-update
is "$(systemctl is-active synapse || true)" "inactive" "what someone stopped stays stopped when there's nothing new"
systemctl start synapse
nacre-check

good=$(change "Another small change" hosting/server/Caddyfile 's/A changed Nacre/A newly changed Nacre/')
echo "$good" >> /srv/passed
calls=$(main_pid livekit) chats=$(main_pid synapse)
echo 'NACRE_ROOM=999999999' >> /etc/nacre/answers
nacre-update && exit 1
is "$(version) $(refused "$good")" "$next 0" "with a full disk the version waits, and isn't refused"
is "$(main_pid livekit) $(main_pid synapse)" "$calls $chats" "chats and calls didn't notice"
sed -i '$d' /etc/nacre/answers

# What the answers say counts without a new version, all of it.
echo 'NACRE_KEEP_DAYS=7' >> /etc/nacre/answers
nacre-update || true
keeps() { curl -fsS --resolve "$name:443:127.0.0.1" "https://$name/.well-known/nacre/keep"; grep -oP 'max_lifetime: \K\S+' /etc/nacre/synapse/homeserver.yaml | head -1; }
is "$(keeps | tr '\n' ' ')" "7 7d " "another time for messages counts at once"
sed -i '$d' /etc/nacre/answers
nacre-update || true
is "$(keeps | tr '\n' ' ')" "30 30d " "and so does taking it back"

# It isn't a number, so nothing works with it, whatever the version. What runs goes on.
echo 'NACRE_KEEP_DAYS=many' >> /etc/nacre/answers
soon
nacre-update && exit 1
is "$(refused "$good")" 0 "when the version before doesn't come up either, it isn't the new one's fault"
sed -i '$d' /etc/nacre/answers
nacre-update || true
nacre-check
is "$(version)" "$next" "the server mends itself once the trouble is over"
is "$(cd / && runuser -u synapse -- psql -qAtX -d synapse -c "select count(*) from registration_tokens where token = '$code'")" 1 "with the data as it was"
soon
# As a power cut in the middle of a download leaves it.
touch /var/lib/nacre/repository/shallow.lock
nacre-update
is "$(version)" "$good" "and then takes the version that waited"
next=$good

broken=$(change "This breaks calls" hosting/server/units/livekit.service 's|^ExecStart=.*|ExecStart=/bin/false|')
echo "$broken" >> /srv/passed
nacre-update && exit 1
is "$(version)" "$next" "a version that breaks calls is taken back"
nacre-check
nacre-update
is "$(version) $(refused "$broken")" "$next 0" "it gets a second try, but not at once"
soon
nacre-update && exit 1
is "$(version) $(refused "$broken")" "$next 1" "after that it isn't tried again"
nacre-check
nacre-update

# Something else on the machine has the port for calls. No version is at fault, and least of all the database.
database() { (cd / && runuser -u postgres -- psql -qAtX -c "select oid from pg_database where datname = 'synapse'"); }
forgot() { cat /var/www/nacre/about/restored 2> /dev/null || echo never; }
# Calls work in this one again.
git checkout -q "$next" -- hosting/server/units/livekit.service
fine=$(change "One more small change" hosting/server/Caddyfile 's/A newly changed Nacre/A changed again Nacre/')
echo "$fine" >> /srv/passed
was="$(database) $(forgot)"
systemctl stop livekit
python3 -c 'import socket, time
taken = socket.socket()
taken.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
taken.bind(("0.0.0.0", 7881))
taken.listen()
time.sleep(3600)' &
thief=$!
sleep 1
nacre-update && exit 1
nacre-update && exit 1
is "$(database) $(forgot)" "$was" "broken calls don't take the database back"
kill $thief
sleep 1
nacre-update || true
nacre-check
is "$(refused "$fine")" 0 "and calls come back by themselves"
soon
nacre-update
is "$(version)" "$fine" "with the version that waited"
next=$fine

has() { (cd / && runuser -u synapse -- psql -qAtX -d synapse -c "select count(*) from registration_tokens where token = '$1'"); }

# What a broken-into Synapse leaves in its database runs with the rights of whoever puts it back.
as_synapse() { (cd / && runuser -u synapse -- psql -qAtX -v ON_ERROR_STOP=1 -d synapse "$@"); }
as_synapse -c 'create table public.witness (who text)' \
  -c "create function public.look() returns boolean language plpgsql as \$\$ begin insert into public.witness values (current_user); return true; end \$\$" \
  -c 'create table public.trap (one int check (public.look()))' -c 'insert into public.trap values (1)'
worse=$(change "This breaks the database" hosting/server/install.sh "s|^say \"Start\"|runuser -u postgres -- psql -d synapse -c 'drop table users cascade'; false|")
echo "$worse" >> /srv/passed
nacre-update && exit 1
is "$(version)" "$next" "a version that breaks the database is taken back"
nacre-check
is "$(cd / && runuser -u synapse -- psql -qAtX -d synapse -c "select count(*) > 0 from public.witness") $(has "$code")" "t 0" "the data from before is there, and no invite code that somebody can have used since"
code=$(nacre-invite 5 1)
restored() { curl -fsS --resolve "$name:443:127.0.0.1" "https://$name/.well-known/nacre/restored"; }
is "$(as_synapse -c 'select distinct who from public.witness')" synapse "and nothing in it ran as postgres"
as_synapse -c 'drop table public.trap, public.witness' -c 'drop function public.look'
before=$(restored)
[ "$before" -gt 1700000000000 ] && echo "ok   and the apps can hear that the database went back"

# Someone who goes after the copy was made, and a table that a broken-into Synapse left to stop every copy.
as_synapse -c "insert into users (name, creation_ts, password_hash) values ('@back:$name', 1, 'x'), ('@self:$name', 1, 'x')" \
  -c 'create table public.mark (one text)' -c "insert into public.mark values ('before the copy')" \
  -c 'alter table public.mark enable row level security' -c 'alter table public.mark force row level security'
nacre-backup
copy=$(sha256sum /var/backups/nacre/synapse-*.dump)
(df() { echo Avail; echo 8; }; export -f df; nacre-backup) && exit 1
is "$(ls /var/backups/nacre | grep -c part || true) $(sha256sum /var/backups/nacre/synapse-*.dump)" "0 $copy" "a copy that doesn't fit leaves nothing behind, and the last one stays"
rm -f /run/nacre-update.lock
systemd-tmpfiles --create nacre.conf
systemctl start nacre-forget
systemctl start nacre-backup
echo "ok   what runs at night does so on a machine that has just started"
for one in nobody synapse; do
  runuser -u $one -- flock -n /run/nacre-update.lock true 2> /dev/null && { echo "$one can stop every update"; exit 1; }
done
echo "ok   nobody but root can stop the updates"
touch -d '4 hours ago' /var/lib/nacre/held
flock /run/nacre-update.lock nacre-update | grep -q 'something else holds the lock'
nacre-update status | grep -q 'something else holds the lock'
nacre-update
[ ! -e /var/lib/nacre/held ] && echo "ok   when something stops them for hours, it's said"

# A library of an earlier version left something in the folder where the program for calls is built.
echo secret > /srv/of-root && chmod 600 /srv/of-root
mkdir -p /var/lib/nacre-build/{.cargo,src/.cargo}
printf '#!/bin/sh\ntouch /tmp/bad-library\nexec "$@"\n' > /var/lib/nacre-build/wrapper
chmod 755 /var/lib/nacre-build/wrapper
printf '[build]\nrustc-wrapper = "/var/lib/nacre-build/wrapper"\n' | tee /var/lib/nacre-build/.cargo/config.toml > /var/lib/nacre-build/src/.cargo/config.toml
ln -s /srv/of-root /var/lib/nacre-build/src/Cargo.toml
chown -hR nacre-build: /var/lib/nacre-build
git checkout -q "$next" -- hosting/server/install.sh
rebuilt=$(change "A change of the program for calls" app/call-token/src/main.rs '$a// Changed.')
echo "$rebuilt" >> /srv/passed
# And a broken-into Synapse holds a table of its own for ever.
as_synapse -c 'create table public.held (one int)'
as_synapse -c begin -c 'lock table public.held in access exclusive mode' -c 'select pg_sleep(3600)' > /dev/null 2>&1 &
sleep 2
nacre-update
is "$(version)" "$rebuilt" "a version with a new program for calls gets in, also when something in the database doesn't let go"
as_synapse -c 'drop table public.held'
is "$(cat /srv/of-root)$(find /var/lib/nacre-build -mindepth 1)" secret "and nothing that an earlier build left behind has a part in it"
[ ! -e /tmp/bad-library ]
as_synapse -c "update public.mark set one = 'after it'"
nacre-person remove back --yes
as_synapse -c "update users set deactivated = 1, password_hash = null where name = '@self:$name'"
# And what a break-in left holds on to the database, and hides the tables from whoever puts it back.
runuser -u postgres -- psql -qX -c 'alter role synapse set search_path = nowhere'
as_synapse -c 'select pg_sleep(3600)' > /dev/null 2>&1 &
nacre-restore < /dev/null && exit 1
is "$(as_synapse -c 'select one from public.mark')" "after it" "without a yes nacre-restore changes nothing"
nacre-restore --yes | tee /tmp/said
nacre-check
is "$(as_synapse -c 'select one from public.mark')" "before the copy" "nacre-restore goes back to the newest copy"
is "$(has "$code")" 0 "with no invite code that somebody has used since"
is "$(as_synapse -c "select deactivated, password_hash is null from users where name = '@back:$name'")" "1|t" "and nobody who was removed since"
is "$(as_synapse -c "select password_hash is null from users where name = '@self:$name'") $(grep -c "remove @self:$name" /tmp/said)" "t 1" "whoever closed their account themselves can't sign in to it, and is named"
is "$(as_synapse -c 'show search_path')" '"$user", public' "no setting of a break-in is left"
[ "$(restored)" -gt "$before" ] && echo "ok   and says so"

cd /
systemctl stop synapse
runuser -u postgres -- psql -qX -c 'alter database synapse rename to elsewhere'
nacre-update again && exit 1
is "$(database)" "" "a server whose database is gone doesn't begin with an empty one"
echo yes | nacre-restore
nacre-check
is "$(as_synapse -c 'select one from public.mark')" "before the copy" "and nacre-restore brings back the newest copy"
# What Synapse can write may not become a part of its program.
[ "$(systemctl show -p Environment synapse | grep -c PYTHONSAFEPATH=1)" = 1 ]
echo 'open("/var/lib/synapse/ran", "w")' | tee /var/lib/synapse/yaml.py > /var/lib/synapse/json.py
chown synapse: /var/lib/synapse/*.py
systemctl restart synapse
nacre-check
[ ! -e /var/lib/synapse/ran ] && echo "ok   and what a break-in left in Synapse's folder doesn't run"
rm /var/lib/synapse/*.py
rm -r "$work"
