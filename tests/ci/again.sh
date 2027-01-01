#!/bin/bash
# again.sh COMMAND...: once more, up to five times, when the command failed only because a server
# that hands out libraries was busy or didn't answer. Everything else fails at once.
out=$(mktemp)
for pause in 30 60 120 240 0; do
  "$@" 2>&1 | tee "$out"
  code=${PIPESTATUS[0]}
  [ "$code" = 0 ] && exit 0
  grep -qE "status code (429|5[0-9][0-9]) from server|Could not (GET|HEAD) '|Read timed out|Connection reset|Too Many Requests" "$out" || exit "$code"
  [ "$pause" = 0 ] && exit "$code"
  echo "A server was busy. Once more in $pause seconds."
  sleep "$pause"
done
