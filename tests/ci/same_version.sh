#!/bin/bash
# Prints the app's version, and fails when it isn't the same everywhere.
set -eu
cd "$(dirname "$0")/../.."
version=$(jq -r .version app/shell/tauri.conf.json)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
for one in "$(sed -n 's/^version = "\(.*\)"$/\1/p' app/Cargo.toml | head -1)" "$(jq -r .version app/ui/package.json)" "$(jq -r .version app/ui/package-lock.json)" \
  "$(grep -A1 '^name = "nacre-app"$' app/Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')"; do
  [ "$one" = "$version" ] || { echo "The version is $version in one place and $one in another" >&2; exit 1; }
done
echo "$version"
