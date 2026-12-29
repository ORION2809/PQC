#!/bin/bash
# Runs B74 again and again. When nothing moves any more, asks each engine what it waits for.
for n in $(seq "$1"); do
  out=/tmp/hunt; rm -rf $out /tmp/b.log
  (timeout 900 tests/ci/on_a_screen.sh node --no-warnings tests/users/bugs.mjs --out $out --offset 1000 --only B74 > /tmp/b.log 2>&1; echo "end $?" >> /tmp/b.log) &
  for s in $(seq 90); do sleep 4; grep -q "^end" /tmp/b.log && break; done
  if grep -q "^end" /tmp/b.log; then echo "$n: $(grep '^B74' /tmp/b.log | cut -c1-60)"; grep -q "STILL\|didn" /tmp/b.log && { cut -c1-2500 /tmp/b.log; echo "== ben"; sed 's/\x1b\[[0-9;]*m//g' $out/world/logs/engine-ben-phone.log | grep -a "WARN\|ERROR" | cut -c1-420 | tail -400; }; wait; sleep 5; continue; fi
  echo "$n: STANDS STILL"; cat /tmp/b.log
  for p in $(pgrep -f 'nacre-bridge /tmp/hunt/'); do kill -USR2 "$p"; done
  sleep 25
  for f in $out/world/logs/engine-*.log; do echo "== engine $f"; tail -c 700000 "$f" | cut -c1-260; done
  exit 0
done
