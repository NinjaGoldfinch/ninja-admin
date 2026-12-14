#!/usr/bin/env bash
# Print the workspace version as a tag (v<version>). With a tag argument, fail
# unless it is exactly that.
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: release-version.sh <Cargo.toml> [tag]" >&2
  exit 2
fi

manifest="$1"
version="$(awk '
  /^\[/ { in_section = ($0 ~ /^\[workspace\.package\][[:space:]]*$/); next }
  in_section && /^[[:space:]]*version[[:space:]]*=/ {
    v = $0
    sub(/^[^=]*=[[:space:]]*"/, "", v)
    sub(/".*$/, "", v)
    print v
    exit
  }
' "$manifest")"

if [ -z "$version" ]; then
  echo "::error::no version under [workspace.package] in $manifest"
  exit 1
fi

if [ "$#" -eq 2 ] && [ "$2" != "v$version" ]; then
  echo "::error::tag $2 does not match the workspace version v$version"
  exit 1
fi

echo "v$version"
