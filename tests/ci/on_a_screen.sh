#!/bin/bash
# [SCREEN=1600x1200x24] on_a_screen.sh COMMAND...: runs a command on a screen that nobody sees, and ends as it ends.
# `xvfb-run` now and then ends as an error although the command was fine: it can't clean up after itself.
set -u
screen=$(mktemp)
Xvfb -displayfd 3 -screen 0 "${SCREEN:-1600x1200x24}" -nolisten tcp 3> "$screen" 2> /dev/null &
server=$!
for _ in $(seq 100); do [ -s "$screen" ] && break; sleep 0.1; done
[ -s "$screen" ] || { echo "The screen didn't start"; exit 1; }
DISPLAY=":$(cat "$screen")" "$@"
code=$?
kill "$server" 2> /dev/null
rm -f "$screen"
exit "$code"
