#!/bin/bash
# fresh_webview.sh take FOLDER: starts a newer Android and takes its web view along.
# fresh_webview.sh give FOLDER: puts it on the phone that runs now.
# The Play Store keeps the web view of every phone up to date, also on an old Android. The test systems
# have no Play Store, and theirs is as old as they are.
set -eu
case "$1" in
  take)
    mkdir -p "$2"
    API=35 NO_APP=1 "$(dirname "$0")/emulator.sh" start
    for one in $(adb shell pm path com.google.android.webview | tr -d '\r' | cut -d: -f2); do adb pull "$one" "$2/" > /dev/null; done
    adb emu kill > /dev/null || true
    for _ in $(seq 30); do pgrep -f qemu-system > /dev/null || break; sleep 1; done
    sudo pkill -9 -f qemu-system || true
    rm -rf /mnt/avd/phone.avd /mnt/avd/phone.ini
    ls -l "$2"
    ;;
  give)
    "$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)/aapt2" dump badging "$2"/*.apk | grep -E "^(package|sdkVersion|minSdkVersion|uses-static-library)" | cut -c1-200 || true
    adb install-multiple -r "$2"/*.apk
    adb shell dumpsys webviewupdate | grep -i 'current webview'
    ;;
esac
