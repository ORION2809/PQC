#!/bin/bash
# emulator.sh start:        starts a new, empty Android phone with the app, and waits until it's ready.
# emulator.sh test COMMAND: runs the test. When the emulator itself stops moving (the test ends with
#                           75 then), it says where the emulator stands, starts a new one, and runs
#                           the whole test again from its beginning. A test that fails isn't repeated.
set -u
AVD=/mnt/avd
export ANDROID_AVD_HOME=$AVD
API=${API:-35}
GPU=${GPU:-host}
image="system-images;android-$API;google_apis;x86_64"

start() {
  # "host" is Mesa's software renderer here. The emulator's own one, SwiftShader, crashed in
  # four runs, each time after about five minutes.
  local screen=
  if [ "$GPU" = host ]; then screen='xvfb-run -a'; export LIBGL_ALWAYS_SOFTWARE=1; fi
  export screen GPU
  nohup bash -c 'ulimit -c unlimited; $screen "$ANDROID_HOME/emulator/emulator" -avd phone -no-window -no-audio -no-boot-anim -no-snapshot -no-metrics -wipe-data \
    -gpu "$GPU" -feature -Vulkan \
    -camera-front emulated -camera-back emulated -memory 3072 -cores 3
    echo "The emulator ended with code $? at $(date -u +%T)"' >> emulator.log 2>&1 &
  timeout 600 adb wait-for-device shell 'while [ -z "$(getprop sys.boot_completed)" ]; do sleep 2; done' || { echo "The emulator doesn't start"; tail -20 emulator.log; return 1; }
  adb shell settings put global window_animation_scale 0
  adb shell getprop ro.build.fingerprint
  adb shell dumpsys webviewupdate | grep -i "current webview" || true
  # The test of a finished file installs it by itself, as a person does.
  [ -n "${NO_APP:-}" ] || adb install -g out/nacre-debug.apk
}

case "$1" in
  start)
    tools="$ANDROID_HOME/cmdline-tools/latest/bin"
    here=$(dirname "$0")
    "$here"/fetch.sh 900 bash -c '(yes || true) | "$0" --install "$1" emulator platform-tools > /dev/null' "$tools/sdkmanager" "$image" || exit 1
    echo no | "$tools/avdmanager" create avd -n phone -k "$image" -d pixel_7
    [ "$GPU" = host ] && "$here"/apt.sh libgl1-mesa-dri libegl1 libglx-mesa0 > /dev/null
    sudo sysctl -w kernel.core_pattern=$AVD/core.%e > /dev/null
    nohup bash -c 'while sleep 10; do echo "$(date -u +%T) $(free -m | sed -n 2p) load $(cut -d" " -f1 /proc/loadavg) emulator $(ps -C qemu-system-x86_64-headless -o rss=,pcpu= | head -1)"; done' > machine.log 2>&1 &
    start
    ;;
  test)
    shift
    for turn in 1 2 3; do
      adb logcat -c
      nohup adb logcat -v time >> logcat-live.txt 2>&1 &
      "$@"
      code=$?
      [ $code = 75 ] || exit $code
      [ $turn = 3 ] && break
      echo "== The emulator stands still, not the app. Where it stands:"
      command -v gdb > /dev/null || sudo apt-get install -yqq gdb > /dev/null || true
      qemu=$(pgrep qemu-system-x86 | head -1)
      [ -n "$qemu" ] && timeout 120 sudo gdb -batch -p "$qemu" -ex 'thread apply all bt 12' 2>&1 | grep -E '^Thread|^#' | cut -c1-170 | head -260
      echo "== A new emulator, and the whole test again ($((turn + 1)) of 3)"
      sudo pkill -9 qemu-system-x86 || true
      sleep 3
      adb kill-server || true
      rm -f $AVD/phone.avd/*.lock
      start || exit 1
    done
    echo 'The emulator stood still three times.'
    exit 1
    ;;
esac
