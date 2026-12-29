#!/bin/bash
# `cargo audit` only looks at packages that come from crates.io, so it says nothing about the two
# libraries that lie in core/ as changed copies. This asks about them by the version they started from.
# A weakness that is found there has to be corrected in the copy: tests/audit_copies.sh [an advisory to leave out]…
set -euo pipefail
cd "$(dirname "$0")/.."
lock=$(mktemp -d)/Cargo.lock
trap 'rm -r "$(dirname "$lock")"' EXIT
awk -v names="$(grep -rhoP --include=Cargo.toml '^name = "\K(matrix-sdk|vodozemac)[^"]*' core | sort -u | paste -sd' ')" '
  BEGIN { split(names, all, " "); for (one in all) ours[all[one]] = 1 }
  /^name = / { name = $3; gsub(/"/, "", name) }
  { print }
  /^version = / && name in ours { print "source = \"registry+https://github.com/rust-lang/crates.io-index\""; found++; name = "" }
  END { if (found < 5) { print "only " found " copies found" > "/dev/stderr"; exit 1 } }
' app/Cargo.lock > "$lock"
# From there, because app/.cargo/audit.toml says what was looked at already.
cd app
cargo audit --file "$lock" "${@/#/--ignore=}"
