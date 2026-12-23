#!/usr/bin/env python3
"""Adds what this app needs to the Android project that `tauri android init` made."""
import html
import pathlib
import re
import shutil

here = pathlib.Path(__file__).resolve().parent
main = here.parent / "gen/android/app/src/main"
manifest = main / "AndroidManifest.xml"
text = manifest.read_text()

wanted = ["CAMERA", "RECORD_AUDIO", "MODIFY_AUDIO_SETTINGS", "POST_NOTIFICATIONS", "VIBRATE",
          "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_MICROPHONE", "FOREGROUND_SERVICE_CAMERA", "FOREGROUND_SERVICE_MEDIA_PLAYBACK",
          "FOREGROUND_SERVICE_SPECIAL_USE"]
lines = [f'    <uses-permission android:name="android.permission.{one}" />' for one in wanted if f".{one}\"" not in text]
# A tablet without a camera can still chat.
lines += [f'    <uses-feature android:name="android.hardware.{one}" android:required="false" />' for one in ("camera", "microphone") if f'hardware.{one}"' not in text]
text = re.sub(r"(<manifest[^>]*>\n)", lambda match: match[1] + "\n".join(lines) + "\n", text, count=1)
# The phone's backup would hold files that nothing can open.
if "android:allowBackup" not in text:
    text = text.replace("<application", '<application\n        android:allowBackup="false"\n        android:dataExtractionRules="@xml/no_backup"', 1)
if ".CallService" not in text:
    why = "Receives end-to-end encrypted messages and calls from the person's own server, without a push service that would learn when they come."
    service = (
        '<service android:name=".CallService" android:exported="false" android:foregroundServiceType="microphone|camera|mediaPlayback|specialUse">'
        f'<property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="{html.escape(why)}" /></service>'
    )
    text = text.replace("</application>", f"    {service}\n    </application>", 1)
manifest.write_text(text)
rules = main / "res/xml/no_backup.xml"
rules.parent.mkdir(parents=True, exist_ok=True)
rules.write_text(
    '<?xml version="1.0" encoding="utf-8"?>\n<data-extraction-rules>\n'
    + "".join(f'  <{kind}><exclude domain="root" path="." /></{kind}>\n' for kind in ("cloud-backup", "device-transfer"))
    + "</data-extraction-rules>\n"
)

package = main / "java/io/github/orion2809/nacre"
for one in ("DeviceSecret.kt", "MainActivity.kt", "CallService.kt"):
    shutil.copy(here / "android" / one, package / one)
keep = main.parents[1] / "proguard-rules.pro"
rule = "-keep class io.github.orion2809.nacre.** { *; }\n"
if rule not in (keep.read_text() if keep.exists() else ""):
    with keep.open("a") as file:
        file.write("\n" + rule)
shutil.copytree(here / "android/res", main / "res", dirs_exist_ok=True)
icons = here.parent / "icons/android"
if icons.exists():
    shutil.copytree(icons, main / "res", dirs_exist_ok=True)
print("The Android project is ready")
