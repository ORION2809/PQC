#!/usr/bin/env python3
"""Adds what this app needs to the Android project that `tauri android init` made."""
import html
import os
import pathlib
import re
import shutil

here = pathlib.Path(__file__).resolve().parent
main = here.parent / "gen/android/app/src/main"
manifest = main / "AndroidManifest.xml"
text = manifest.read_text()

wanted = ["CAMERA", "RECORD_AUDIO", "MODIFY_AUDIO_SETTINGS", "POST_NOTIFICATIONS", "VIBRATE",
          "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_MICROPHONE", "FOREGROUND_SERVICE_CAMERA", "FOREGROUND_SERVICE_MEDIA_PLAYBACK",
          # So that the screen goes dark at the ear.
          "WAKE_LOCK",
          "FOREGROUND_SERVICE_SPECIAL_USE", "HIDE_OVERLAY_WINDOWS", "RECEIVE_BOOT_COMPLETED", "BLUETOOTH_CONNECT",
          # Without it, the page doesn't hear that the phone is back in a network, and neither does a call.
          "ACCESS_NETWORK_STATE"]
lines = [f'    <uses-permission android:name="android.permission.{one}" />' for one in wanted if f".{one}\"" not in text]
# Until Android 11 a headset needs this one. Nobody is asked for it.
if 'permission.BLUETOOTH"' not in text:
    lines.append('    <uses-permission android:name="android.permission.BLUETOOTH" android:maxSdkVersion="30" />')
# A tablet without a camera can still chat.
lines += [f'    <uses-feature android:name="android.hardware.{one}" android:required="false" />' for one in ("camera", "microphone") if f'hardware.{one}"' not in text]
text = re.sub(r"(<manifest[^>]*>\n)", lambda match: match[1] + "\n".join(lines) + "\n", text, count=1)
# A backup, or a move to a new phone, would bring files along that nothing can open there.
if "android:allowBackup" not in text:
    text = text.replace("<application", '<application\n        android:allowBackup="false"\n        android:dataExtractionRules="@xml/no_backup"', 1)
# Android 9 and 10 let another app put its own screen into the same task otherwise.
if "android:taskAffinity" not in text:
    text = text.replace("<activity", '<activity\n            android:taskAffinity=""', 1)
# Android starts the screen anew when one of these changes, and the page and its engine don't survive
# that: the app stood still until it was closed. The app takes them as they come instead.
changes = re.search(r'android:configChanges="([^"]*)"', text)
kept = changes[1].split("|") if changes else []
kept += [one for one in ("orientation", "screenSize", "smallestScreenSize", "screenLayout", "keyboard", "keyboardHidden", "navigation", "touchscreen", "uiMode", "locale", "layoutDirection", "density", "fontScale", "fontWeightAdjustment", "colorMode", "mcc", "mnc") if one not in kept]
# A new wallpaper gives the whole phone new colors, and that comes as a change too. Only a newer SDK knows the word.
sdk = re.search(r"compileSdk\s*=\s*(\d+)", (main.parent.parent / "build.gradle.kts").read_text())
words = pathlib.Path(os.environ.get("ANDROID_HOME", "/none")) / f"platforms/android-{sdk[1] if sdk else 0}/data/res/values/attrs_manifest.xml"
if words.is_file():
    kept += [one for one in ("grammaticalGender", "assetsPaths") if one not in kept and f'<flag name="{one}"' in words.read_text()]
print("Goes on through", "|".join(kept))
line = f'android:configChanges="{"|".join(kept)}"'
text = text.replace(changes[0], line, 1) if changes else text.replace("<activity", f"<activity\n            {line}", 1)
if ".CallService" not in text:
    why = "Receives end-to-end encrypted messages and calls from the person's own server, without a push service that would learn when they come."
    service = (
        '<service android:name=".CallService" android:exported="false" android:foregroundServiceType="microphone|camera|mediaPlayback|specialUse">'
        f'<property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="{html.escape(why)}" /></service>'
    )
    text = text.replace("</application>", f"    {service}\n    </application>", 1)
if ".LookAgain" not in text:
    text = text.replace("</application>", '    <receiver android:name=".LookAgain" android:exported="false" />\n    </application>', 1)
if ".AfterStart" not in text:
    after = "".join(f'<action android:name="android.intent.action.{one}" />' for one in ("BOOT_COMPLETED", "MY_PACKAGE_REPLACED"))
    receiver = f'<receiver android:name=".AfterStart" android:exported="false"><intent-filter>{after}</intent-filter></receiver>'
    text = text.replace("</application>", f"    {receiver}\n    </application>", 1)
# A library of the system's would fetch a font for emoji from Google's services at every start, for texts
# that this app doesn't have. While it does, Android closes the app when those services restart.
if "EmojiCompatInitializer" not in text:
    text = text.replace("<manifest ", '<manifest xmlns:tools="http://schemas.android.com/tools" ', 1)
    without = (
        '<provider android:name="androidx.startup.InitializationProvider" android:authorities="${applicationId}.androidx-startup"'
        ' android:exported="false" tools:node="merge"><meta-data android:name="androidx.emoji2.text.EmojiCompatInitializer" tools:node="remove" /></provider>'
    )
    text = text.replace("</application>", f"    {without}\n    </application>", 1)
# The system's web view would tell Google how it is used and when it crashes, with this app's name, and
# look up addresses there. It only ever shows the app's own page.
for name, value in (("MetricsOptOut", "true"), ("EnableSafeBrowsing", "false")):
    if f"WebView.{name}" not in text:
        text = text.replace("</application>", f'    <meta-data android:name="android.webkit.WebView.{name}" android:value="{value}" />\n    </application>', 1)
manifest.write_text(text)
rules = main / "res/xml/no_backup.xml"
rules.parent.mkdir(parents=True, exist_ok=True)
kinds = ("root", "file", "database", "sharedpref", "external", "device_root", "device_file", "device_database", "device_sharedpref")
nothing = "".join(f'<exclude domain="{one}" path="." />' for one in kinds)
rules.write_text(
    '<?xml version="1.0" encoding="utf-8"?>\n<data-extraction-rules>\n'
    + "".join(f"  <{kind}>{nothing}</{kind}>\n" for kind in ("cloud-backup", "device-transfer"))
    + "</data-extraction-rules>\n"
)

package = main / "java/io/github/orion2809/nacre"
for one in ("DeviceSecret.kt", "MainActivity.kt", "CallService.kt", "Ring.kt"):
    shutil.copy(here / "android" / one, package / one)
keep = main.parents[1] / "proguard-rules.pro"
rule = "-keep class io.github.orion2809.nacre.** { *; }\n"
if rule not in (keep.read_text() if keep.exists() else ""):
    with keep.open("a") as file:
        file.write("\n" + rule)
shutil.copytree(here / "android/res", main / "res", dirs_exist_ok=True)
# The engine is by far the largest part. Packed, it takes a third of the time to download.
gradle = main.parents[1] / "build.gradle.kts"
text = gradle.read_text()
if "useLegacyPackaging" not in text:
    text, changed = re.subn(r"(?m)^android \{\n", "android {\n    packaging { jniLibs { useLegacyPackaging = true } }\n", text, count=1)
    assert changed, "The Android project looks different now"
    gradle.write_text(text)
# What builds the app is the file that was looked at when this was written. A new version of it needs its
# sum here: it stands at the same address with ".sha256" behind it.
SUMS = {"gradle-9.9.2-bin.zip": "971fcd7150ca4ba04852c0b2ca0d2d0ab9468e14b03473eab19528809914c76b"}
wrapper = main.parents[2] / "gradle/wrapper/gradle-wrapper.properties"
text = wrapper.read_text()
if "distributionSha256Sum" not in text:
    name = re.search(r"distributionUrl=.*/(\S+)", text)[1]
    assert name in SUMS, f"{name} is new here. Put its sum into {pathlib.Path(__file__).name}"
    wrapper.write_text(f"{text.rstrip()}\ndistributionSha256Sum={SUMS[name]}\n")
icons = here.parent / "icons/android"
if icons.exists():
    shutil.copytree(icons, main / "res", dirs_exist_ok=True)
print("The Android project is ready")
