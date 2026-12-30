#!/bin/bash
# fresh_webview.sh take FOLDER: starts a newer Android and takes its web view along.
# fresh_webview.sh give FOLDER: puts it on the phone that runs now, which needs Android 10 or later.
# The Play Store keeps the web view of every phone up to date, also on an old Android. The test systems
# have no Play Store, and theirs is as old as they are.
set -eu
case "$1" in
  take)
    mkdir -p "$2"
    API=35 NO_APP=1 "$(dirname "$0")/emulator.sh" start
    adb root > /dev/null; adb wait-for-device
    view=$(adb shell pm path com.google.android.webview | tr -d '\r' | cut -d: -f2)
    # What the web view shares with Chrome lies in a package of its own, which Android lists nowhere.
    library=$(adb shell 'find /data/app /product/app /system/app /system/product/app -ipath "*trichromelibrary*" -name "*.apk" 2> /dev/null' | tr -d '\r' | head -1)
    echo "$view and ${library:-no library}"
    adb pull "$view" "$2/2-webview.apk"
    [ -z "$library" ] || adb pull "$library" "$2/1-library.apk"
    adb emu kill > /dev/null || true
    for _ in $(seq 30); do pgrep -f qemu-system > /dev/null || break; sleep 1; done
    sudo pkill -9 -f qemu-system || true
    rm -rf /mnt/avd/phone.avd /mnt/avd/phone.ini
    ;;
  give)
    for one in "$2"/*.apk; do adb install -r "$one"; done
    adb shell dumpsys webviewupdate | grep -i 'current webview package'
    ;;
esac
