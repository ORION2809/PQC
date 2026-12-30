#!/bin/bash
# The whole test with one person on the iPhone simulator that simulator.sh started.
#   tests/ui/on_the_simulator.sh 18 built/Nacre.app out/evidence
# A Mac that has too much to do can lose the simulator's sound: iOS never answers the web view that asks
# to play something, and the whole page waits for that answer. The sample that device.mjs takes shows it
# by that one function of iOS. Nothing after it says anything about the app, so the test runs once more
# from its start, on a simulator that has just been started. What it finds then counts.
set -uo pipefail
said=$(mktemp)
NACRE_PHONE=ios node tests/ui/e2e.mjs "$3" 2>&1 | tee "$said"
how=${PIPESTATUS[0]}
if [ "$how" -ne 0 ] && grep -q 'RemoteAudioSession::tryToSetActiveInternal' "$said"; then
  echo "The simulator's sound stood still, so the test begins again on a fresh one."
  tests/ui/simulator.sh "$1" "$2"
  NACRE_PHONE=ios node tests/ui/e2e.mjs "$3-again"
  how=$?
fi
exit "$how"
