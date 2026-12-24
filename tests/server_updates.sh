#!/bin/bash
# Tries what nacre-update does with a good version, one that didn't pass, and two that break.
# Runs on the clean machine of .github/workflows/server.yml, against a copy of the repository there.
set -euo pipefail
# Here only this file looks for updates, not the timer.
mkdir -p /etc/systemd/system/nacre-update.timer.d
printf '[Timer]\nOnBootSec=\nOnUnitInactiveSec=\nOnActiveSec=1week\n' > /etc/systemd/system/nacre-update.timer.d/test.conf
systemctl daemon-reload
systemctl restart nacre-update.timer
while systemctl is-active -q nacre-update.service; do sleep 1; done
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

broken=$(change "This breaks calls" hosting/server/units/livekit.service 's|^ExecStart=.*|ExecStart=/bin/false|')
echo "$broken" >> /srv/passed
nacre-update && exit 1
is "$(version)" "$next" "a version that breaks calls is taken back"
nacre-check
is "$(nacre-update status | tail -1)" "Refused: $broken" "it isn't tried again"
nacre-update

worse=$(change "This breaks the database" hosting/server/install.sh "s|^say \"Start\"|runuser -u postgres -- psql -d synapse -c 'drop table users cascade'; false|")
echo "$worse" >> /srv/passed
nacre-update && exit 1
is "$(version)" "$next" "a version that breaks the database is taken back"
nacre-check
is "$(cd / && runuser -u synapse -- psql -qAtX -d synapse -c "select count(*) from registration_tokens where token = '$code'")" 1 "the data from before is there"
cd / && rm -r "$work"
