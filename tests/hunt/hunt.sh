#!/bin/bash
# Runs B74 again and again. When nothing moves any more, asks each engine what it waits for.
for n in $(seq "$1"); do
  out=/tmp/hunt; rm -rf $out /tmp/b.log
  (timeout 900 tests/ci/on_a_screen.sh node --no-warnings tests/users/bugs.mjs --out $out --offset 1000 --only B74 > /tmp/b.log 2>&1; echo "end $?" >> /tmp/b.log) &
  for s in $(seq 90); do sleep 4; grep -q "^end" /tmp/b.log && break; done
  if grep -q "^end" /tmp/b.log; then echo "$n: $(grep '^B74' /tmp/b.log | cut -c1-60)"; grep -q "STILL\|didn" /tmp/b.log && cut -c1-1500 /tmp/b.log; wait; sleep 5; continue; fi
  echo "$n: STANDS STILL"; cat /tmp/b.log
  for p in $(pgrep -f 'nacre-bridge /tmp/hunt/.*ben-phone'); do
    sudo gdb -p "$p" -batch -ex 'thread apply all bt 40' 2> /dev/null | grep -v '^\[New LWP' > /tmp/gdb-$p.txt
    kill -USR2 "$p"
  done
  sleep 30
  for f in /tmp/gdb-*.txt; do echo "== $f"; cut -c1-260 "$f" | head -1500; done
  echo "== engine"; tail -c 900000 $out/world/logs/engine-ben-phone.log | cut -c1-260
  exit 0
done
