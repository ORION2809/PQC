#!/bin/bash
# again.sh COMMAND...: once more, up to five times, when the command failed only because a server
# that hands out libraries, or knows their weaknesses, was busy or didn't answer. Everything else fails at once.
out=$(mktemp)
for pause in 30 60 120 240 0; do
  "$@" 2>&1 | tee "$out"
  code=${PIPESTATUS[0]}
  [ "$code" = 0 ] && exit 0
  grep -qE "status code (429|5[0-9][0-9]) from server|Could not (GET|HEAD) '|Read timed out|Connection reset|Too Many Requests|couldn't fetch advisory database|audit endpoint returned an error|ECONN|ETIMEDOUT|EAI_AGAIN|ENOTFOUND|socket hang up|error sending request|urlopen error|HTTP Error (429|5[0-9][0-9])|timed out|Max retries exceeded|IncompleteRead|[Tt]emporary failure in name" "$out" || exit "$code"
  [ "$pause" = 0 ] && exit "$code"
  echo "A server was busy. Once more in $pause seconds."
  sleep "$pause"
done
