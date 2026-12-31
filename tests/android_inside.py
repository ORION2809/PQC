#!/usr/bin/env python3
"""Looks at what a finished Android app says about itself: what it may do, and what other apps can reach.

  tests/android_inside.py <file.apk>...

The build puts both together from the manifests of all libraries, so a new version of one can add to it
without a line changing here. What isn't in the two lists below has to be looked at first.
"""

import os
import re
import subprocess
import sys
import zipfile
from pathlib import Path

NAME = "io.github.orion2809.nacre"
MAY = {f"android.permission.{one}" for one in """CAMERA RECORD_AUDIO MODIFY_AUDIO_SETTINGS POST_NOTIFICATIONS VIBRATE
    FOREGROUND_SERVICE FOREGROUND_SERVICE_MICROPHONE FOREGROUND_SERVICE_CAMERA FOREGROUND_SERVICE_MEDIA_PLAYBACK
    FOREGROUND_SERVICE_SPECIAL_USE HIDE_OVERLAY_WINDOWS INTERNET RECEIVE_BOOT_COMPLETED WAKE_LOCK ACCESS_NETWORK_STATE
    BLUETOOTH BLUETOOTH_CONNECT""".split()}
MAY.add(f"{NAME}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION")
# Name and the permission that a caller needs. DUMP is one that only the system and a computer at the cable have.
OPEN = {(f"{NAME}.MainActivity", None), ("androidx.profileinstaller.ProfileInstallReceiver", "android.permission.DUMP")}


def elements(tree):
    """Every element of the manifest as (kind, attributes, kinds of the elements inside)."""
    path = []
    for line in tree.splitlines():
        depth = len(line) - len(line.lstrip())
        if element := re.match(r" *E: ([\w-]+)", line):
            while path and path[-1][0] >= depth:
                path.pop()
            one = (element[1], {}, set())
            for _, above in path:
                above[2].add(one[0])
            path.append((depth, one))
            yield one
        elif attribute := re.match(r' *A: (?:.*:)?(\w+)(?:\(0x[0-9a-f]+\))?=(?:"([^"]*)"|(\S+))', line):
            path[-1][1][1][attribute[1]] = attribute[2] if attribute[2] is not None else attribute[3]


def look(tree, libraries):
    found = list(elements(tree))
    [app] = [has for kind, has, _ in found if kind == "application"]
    wrong = [f"it may be debugged ({app['debuggable']})"] if app.get("debuggable", "false") != "false" else []
    for what in ("allowBackup", "usesCleartextTraffic"):
        if app.get(what) != "false":
            wrong.append(f"{what} is {app.get(what)}")
    asked = {has["name"] for kind, has, _ in found if kind.startswith("uses-permission")}
    wrong += [f"it asks for {one}" for one in sorted(asked - MAY)]
    for kind, has, inside in found:
        if kind in ("activity", "activity-alias", "service", "receiver", "provider"):
            # Without a word about it, one that names what it answers to is open.
            if has.get("exported", str("intent-filter" in inside).lower()) != "false":
                if (one := (has["name"], has.get("permission"))) not in OPEN:
                    wrong.append(f"other apps can reach {one[0]}")
    wrong += [f"{name} has no guard on its stack" for name, code in libraries if b"__stack_chk_fail" not in code]
    return wrong if asked and libraries else [*wrong, "this didn't look at the app at all"]


if __name__ == "__main__":
    tools = Path(os.environ["ANDROID_HOME"], "build-tools").iterdir()
    aapt2 = max(tools, key=lambda one: [int(n) for n in re.findall(r"\d+", one.name)]) / "aapt2"
    bad = not sys.argv[1:]
    for apk in sys.argv[1:]:
        tree = subprocess.run([aapt2, "dump", "xmltree", "--file", "AndroidManifest.xml", apk], check=True, capture_output=True, text=True).stdout
        with zipfile.ZipFile(apk) as file:
            libraries = [(name, file.read(name)) for name in file.namelist() if name.endswith(".so")]
        for one in look(tree, libraries):
            print(f"{apk}: {one}")
            bad = True
    sys.exit(bad or print("Nothing new in what the app may do and what other apps can reach"))
