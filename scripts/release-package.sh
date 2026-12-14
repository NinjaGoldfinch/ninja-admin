#!/usr/bin/env bash
# Pack the binary and version.json into the release tarball, with SHA256SUMS.
# Every input is checked before anything is written to <out_dir>.
# A failure after writing removes what this run wrote, so no partial package
# is left.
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
asset="ninja-admin-hub-x86_64-linux.tar.gz"

if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "::error::the tag is not vMAJOR.MINOR.PATCH"
  exit 1
fi
if ! [[ "$commit" =~ ^[0-9a-f]{64}$ ]]; then
  echo "::error::the commit is not 64 lowercase hex characters"
  exit 1
fi
if ! [[ "$built_at" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]]; then
  echo "::error::the build time is not YYYY-MM-DDTHH:MM:SSZ"
  exit 1
fi
if [ ! -f "$bin" ]; then
  echo "::error::the binary is not a regular file"
  exit 1
fi

stage="$(mktemp -d)"
made_out=""
wrote_asset=""
wrote_sums=""
cleanup() {
  status=$?
  rm -rf "$stage"
  if [ "$status" -ne 0 ]; then
    if [ -n "$wrote_asset" ]; then rm -f "$out/$asset"; fi
    if [ -n "$wrote_sums" ]; then rm -f "$out/SHA256SUMS" 2>/dev/null || true; fi
    if [ -n "$made_out" ]; then rmdir "$out" 2>/dev/null || true; fi
  fi
  exit "$status"
}
trap cleanup EXIT

mkdir -m 0755 "$stage/ninja-admin-hub"
install -m 0755 "$bin" "$stage/ninja-admin-hub/ninja-admin-hub"
printf '{"version":"%s","commit":"%s","built_at":"%s"}\n' \
  "${tag#v}" "$commit" "$built_at" >"$stage/ninja-admin-hub/version.json"
chmod 0644 "$stage/ninja-admin-hub/version.json"

if [ ! -e "$out" ]; then made_out=1; fi
mkdir -p "$out"
wrote_asset=1
tar --sort=name --owner=0 --group=0 --numeric-owner -C "$stage" \
  -czf "$out/$asset" ninja-admin-hub
wrote_sums=1
(
  cd "$out"
  sha256sum "$asset" >SHA256SUMS
  sha256sum --strict -c SHA256SUMS
)
