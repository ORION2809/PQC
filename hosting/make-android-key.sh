#!/bin/bash
# For the owner of the repository, once, on their own Mac. Makes the key that signs the Android app,
# and gives GitHub a copy that only a release from main can use.
#
#     bash hosting/make-android-key.sh
#
# The key has to stay the same for as long as the app exists. Without it nobody can bring people a new
# version, and whoever steals it can. So it ends up in two places besides GitHub: a locked file, and
# the password for it in your password manager. Neither is shown here, and neither goes anywhere else.
set -euo pipefail
repo=ORION2809/PQC
folder=${1:-$HOME/Documents/Nacre Android key}
file=$folder/nacre-android.p12
fail() { echo "$*" >&2; exit 1; }

command -v gh > /dev/null || fail "GitHub's program gh isn't here. Install it from https://cli.github.com and run this again."
me=$(gh api user --jq .login 2> /dev/null) || fail "Sign in first: gh auth login"
[ "$(gh api "repos/$repo" --jq .permissions.admin)" = true ] || fail "You're signed in at GitHub as $me, who doesn't own $repo. Use: gh auth switch"
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"; unset password' EXIT
# GitHub never gives the key back, so without this it would be made a second time on another Mac.
before=$(gh variable get ANDROID_FINGERPRINT --repo "$repo" --env release 2>&1) || {
  grep -qi 'not found\|404' <<< "$before" || fail "GitHub didn't say whether there is a key already: $before"
  before=
}
if [ -e "$file" ]; then
  # It's never made a second time. But GitHub may not have all of it, if this was stopped half way.
  echo "There is a key already: $file. GitHub gets it once more."
  read -r -s -p "Paste its password from your password manager: " password
  echo
  export password
  openssl pkcs12 -in "$file" -passin env:password -nokeys 2> /dev/null > "$work/cert.pem" && grep 'BEGIN CERTIFICATE' "$work/cert.pem" > /dev/null ||
    fail "That password doesn't open it. If no version of the app was ever signed with this key, move the file somewhere else and run this again."
  fingerprint=$(openssl x509 -in "$work/cert.pem" -noout -fingerprint -sha256 | cut -d= -f2)
  [ -z "$before" ] || [ "$before" = "$fingerprint" ] || fail "GitHub knows another key, $before. Nobody could update from one to the other, so nothing was changed."
else
  [ -z "$before" ] || fail "GitHub has the key $before already, and it isn't in $folder. Bring the file there first. With a new key nobody could update the app that they have."
  password=$(openssl rand -base64 30 | tr -d '/+=\n' | cut -c1-32)
  export password
  openssl req -x509 -newkey rsa:4096 -sha256 -days 10950 -subj "/CN=Nacre Chat" -keyout "$work/key.pem" -out "$work/cert.pem" -passout env:password 2> /dev/null
  openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" -name nacre -out "$work/nacre-android.p12" -passin env:password -passout env:password
  openssl pkcs12 -in "$work/nacre-android.p12" -passin env:password -nokeys 2> /dev/null | grep 'BEGIN CERTIFICATE' > /dev/null || fail "The key file can't be read back."
  fingerprint=$(openssl x509 -in "$work/cert.pem" -noout -fingerprint -sha256 | cut -d= -f2)

  printf %s "$password" | pbcopy
  echo
  echo "1. The password for the key is copied. Save it in your password manager as \"Nacre Android key\"."
  read -r -p "   Press Enter when it's saved. "
  read -r -s -p "2. Paste it here from your password manager, to be sure: " again
  echo
  [ "$again" = "$password" ] || { printf '' | pbcopy; fail "That's another one. Nothing was kept, so run this again."; }
  unset again
  printf '' | pbcopy
  # Not any earlier: without its password the file is worth nothing.
  mkdir -p "$folder"
  cp "$work/nacre-android.p12" "$file"
fi

# Only a run on main gets the key, and only after you pressed "Approve".
id=$(gh api user --jq .id)
gh api -X PUT "repos/$repo/environments/release" --input - > /dev/null <<JSON
{"reviewers": [{"type": "User", "id": $id}], "deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}
JSON
gh api "repos/$repo/environments/release/deployment-branch-policies" --jq '.branch_policies[].name' | grep -x main > /dev/null ||
  gh api -X POST "repos/$repo/environments/release/deployment-branch-policies" -f name=main > /dev/null
base64 < "$file" | gh secret set ANDROID_KEY --repo "$repo" --env release
printf %s "$password" | gh secret set ANDROID_KEY_PASSWORD --repo "$repo" --env release
gh variable set ANDROID_FINGERPRINT --repo "$repo" --env release --body "$fingerprint"
# People who find a weakness can then tell you without telling everyone.
gh api -X PUT "repos/$repo/private-vulnerability-reporting" > /dev/null && echo "Private reports of weaknesses are on."

echo
echo "Done. Copy the folder \"$folder\" to a second place, such as a USB stick."
echo "Its fingerprint, which anyone may know: $fingerprint"
