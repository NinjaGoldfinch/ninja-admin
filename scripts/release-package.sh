#!/usr/bin/env bash
# Usage: release-package.sh <binary> <tag> <commit> <built_at> <out_dir>
# Writes <out_dir>/ninja-admin-hub-x86_64-linux.tar.gz, with one top-level
# directory holding the binary and version.json, and <out_dir>/SHA256SUMS.
set -euo pipefail

if [ "$#" -ne 5 ]; then
  echo "usage: release-package.sh <binary> <tag> <commit> <built_at> <out_dir>" >&2
  exit 2
fi
bin="$1"
tag="$2"
commit="$3"
built_at="$4"
out="$5"

name="ninja-admin-hub"
asset="$name-x86_64-linux.tar.gz"

if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "::error::tag '$tag' is not a v<major>.<minor>.<patch> tag"
  exit 1
fi
if ! [[ "$commit" =~ ^[0-9a-f]{40}$ ]]; then
  echo "::error::commit is not 40 lowercase hexadecimal characters"
  exit 1
fi
if ! [[ "$built_at" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]]; then
  echo "::error::built_at is not YYYY-MM-DDTHH:MM:SSZ"
  exit 1
fi
if [ ! -f "$bin" ]; then
  echo "::error::binary $bin does not exist"
  exit 1
fi

mkdir -p "$out"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

mkdir "$stage/$name"
install -m 0755 "$bin" "$stage/$name/$name"
printf '{"version":"%s","commit":"%s","built_at":"%s"}\n' \
  "${tag#v}" "$commit" "$built_at" >"$stage/$name/version.json"
chmod 0644 "$stage/$name/version.json"

tar --sort=name --owner=0 --group=0 --numeric-owner \
  -C "$stage" -czf "$out/$asset" "$name"

(cd "$out" && sha256sum "$asset" >SHA256SUMS && sha256sum --strict -c SHA256SUMS)
