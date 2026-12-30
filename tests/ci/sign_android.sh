#!/bin/bash
# sign_android.sh UNSIGNED.apk TO.apk: signs with key.p12 and its password in KEY_PASSWORD, and prints the key's fingerprint.
set -euo pipefail
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
"$tools/zipalign" -P 16 -f 4 "$1" "$2.part"
"$tools/apksigner" sign --ks "${KEY:-key.p12}" --ks-type PKCS12 --ks-key-alias nacre --ks-pass env:KEY_PASSWORD --out "$2" "$2.part"
rm -f "$2.part" "$2.idsig"
"$tools/apksigner" verify --min-sdk-version 28 --print-certs "$2" | sed -n 's/^.*certificate SHA-256 digest: //p' | sort -u
