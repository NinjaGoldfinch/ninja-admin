#!/usr/bin/env bash
# Fail unless `<binary> --version` prints exactly
# `ninja-admin-hub <version> (<commit>)`.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: release-check-version.sh <binary> <version> <commit>" >&2
  exit 2
fi

bin="$1"
version="$2"
commit="$3"

if [ -z "$version" ] || [ -z "$commit" ]; then
  echo "::error::the version and the commit must not be empty"
  exit 1
fi

expected="ninja-admin-hub $version ($commit)"
if ! actual="$("$bin" --version)"; then
  echo "::error::the binary did not start or --version failed"
  exit 1
fi

if [ "$actual" != "$expected" ]; then
  echo "::error::--version mismatch: expected '$expected', got '$actual'"
  exit 1
fi
echo "$actual"
