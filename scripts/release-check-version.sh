#!/usr/bin/env bash
# Usage: release-check-version.sh <binary> <version-without-v> <commit>
# Fails unless `<binary> --version` prints exactly
# `ninja-admin-hub <version> (<commit>)`.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: release-check-version.sh <binary> <version> <commit>" >&2
  exit 2
fi
bin="$1"
version="$2"
commit="$3"

want="ninja-admin-hub $version ($commit)"
got="$("$bin" --version)"
if [ "$got" != "$want" ]; then
  echo "::error::--version printed '$got', expected '$want'"
  exit 1
fi
echo "$got"
