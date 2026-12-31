#!/bin/bash
# Starts an iPhone simulator with this version of iOS and the app on it. No other stays on.
#   tests/ui/simulator.sh 26 out/Nacre.app
set -euo pipefail
xcrun simctl shutdown all
phone=$(xcrun simctl list devices available -j | python3 -c "
import json, sys
found = [(kind, one['udid'], one['name']) for kind, group in json.load(sys.stdin)['devices'].items()
         if f'iOS-{sys.argv[1]}-' in kind for one in group if one['name'].startswith('iPhone')]
kind, phone, name = max(found, key=lambda one: ([int(part) for part in one[0].split('iOS-')[1].split('-')], one[2] in ('iPhone 16', 'iPhone 17')))
print(kind, name, file=sys.stderr)
print(phone)" "$1")
xcrun simctl boot "$phone"
xcrun simctl bootstatus "$phone" | tail -1
xcrun simctl install booted "$2"
# A phone that has just started keeps the whole Mac busy for minutes, and then every tap takes too long.
# So does the first start of a web view. Both happen here, before the test counts.
sudo -n mdutil -a -i off > /dev/null 2>&1 || true
# One low number isn't enough: between two waves of that work it goes down for a moment, and in the next
# wave calls don't ring in time. So it has to stay low for a minute.
calm() {
  low=0
  for _ in $(seq "$1"); do
    load=$(sysctl -n vm.loadavg | awk '{print int($2)}')
    if [ "$load" -lt 10 ]; then low=$((low + 1)); else low=0; fi
    [ "$low" -ge 6 ] && return
    sleep 10
  done
  echo "Still busy after $1 looks, load $(sysctl -n vm.loadavg):"
  top -l 2 -n 8 -o cpu -stats command,cpu | tail -8
}
calm 150
xcrun simctl launch booted io.github.orion2809.nacre || true
sleep 30
calm 90
xcrun simctl terminate booted io.github.orion2809.nacre || true
echo "Ready at $(date -u +%T), load $(sysctl -n vm.loadavg)"
