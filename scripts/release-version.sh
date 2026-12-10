#!/usr/bin/env bash
# Usage: release-version.sh <Cargo.toml> [tag]
# Prints v<version>, the version under [workspace.package]. With a tag, exits 1
# unless the tag is exactly v<version>.
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: release-version.sh <Cargo.toml> [tag]" >&2
  exit 2
fi
manifest="$1"
tag="${2-}"

version="$(awk '
  /^\[/ { in_section = ($0 == "[workspace.package]") ; next }
  in_section && /^version[[:space:]]*=/ {
    v = $0
    sub(/^version[[:space:]]*=[[:space:]]*"/, "", v)
    sub(/".*$/, "", v)
    print v
    exit
  }
' "$manifest")"

if [ -z "$version" ]; then
  echo "::error::no version under [workspace.package] in $manifest"
  exit 1
fi
expected="v$version"

if [ -n "$tag" ] && [ "$tag" != "$expected" ]; then
  echo "::error::tag $tag does not match the workspace version $expected"
  exit 1
fi
echo "$expected"
