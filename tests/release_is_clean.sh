#!/bin/bash
# Looks into the packages of a release build for the switches that only a test build may have.
#
#   tests/release_is_clean.sh <package>...
set -euo pipefail
[ $# -gt 0 ]
bad=0
for package in "$@"; do
  inside=$(mktemp -d)
  case $package in
    *.apk | *.aab) unzip -q "$package" -d "$inside" ;;
    *.deb) dpkg-deb -x "$package" "$inside" ;;
    *.AppImage) (package=$(realpath "$package") && chmod +x "$package" && cd "$inside" && "$package" --appimage-extract > /dev/null) ;;
    *.msi | *.exe) 7z x -bso0 -o"$inside" "$package" ;;
    *) echo "What is $package?"; exit 1 ;;
  esac
  # The app's name has to be there, or this didn't look at the app at all.
  grep -rqaF io.github.orion2809 "$inside" || { echo "The app isn't in $package"; bad=1; }
  if found=$(grep -rhaoE 'NACRE_(TEST[A-Z_]*|CALL_SERVICE)' "$inside" | sort -u) && [ -n "$found" ]; then
    echo "Test code in $package: $(echo $found)"
    bad=1
  fi
  case $package in *.apk) "$(dirname "$0")/android_inside.py" "$package" || bad=1 ;; esac
  rm -r "$inside"
done
[ $bad = 0 ] && echo "No test code in $# packages"
exit $bad
