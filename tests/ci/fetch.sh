#!/bin/bash
# fetch.sh SECONDS COMMAND...: for commands that only load something. When one hangs or fails, it's
# started again, up to four times.
limit=$1; shift
for pause in 5 20 60 0; do
  if command -v timeout > /dev/null; then timeout -k 10 "$limit" "$@"; else "$@"; fi && exit 0
  [ $pause = 0 ] && exit 1
  echo "It didn't load. Once more in $pause seconds."
  sleep $pause
done
