#!/usr/bin/env bash
# Set the workspace version in ./Cargo.toml and let Cargo.lock follow. Run it
# from the repository root (`just bump-version <X.Y.Z>` does). It changes the
# `version` line under [workspace.package] and nothing else, then runs
# `cargo update --workspace --offline`. It never commits, tags or pushes.
set -euo pipefail

usage() {
  echo "usage: bump-version.sh <X.Y.Z>" >&2
  exit 2
}

[ "$#" -eq 1 ] || usage
new="$1"
here="$(dirname "$0")"

# Three dot-separated integers, no sign, no leading zeros, at most nine digits
# each so that shell arithmetic cannot overflow.
shape='(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})'
is_version() {
  case "$1" in
    *'
'*) return 1 ;;
  esac
  printf '%s' "$1" | grep -Eqx "$shape"
}
if ! is_version "$new"; then
  echo "bump-version.sh: '$new' is not X.Y.Z (three integers, no leading zeros, at most 9 digits each)" >&2
  exit 2
fi

for f in Cargo.toml Cargo.lock; do
  if [ ! -f "$f" ]; then
    echo "bump-version.sh: no $f (a regular file) in $(pwd); run this from the repository root" >&2
    exit 1
  fi
done

if ! current_tag="$(bash "$here/release-version.sh" Cargo.toml)"; then
  echo "bump-version.sh: cannot read the version under [workspace.package] in Cargo.toml; edit it by hand" >&2
  exit 1
fi
old="${current_tag#v}"
if ! is_version "$old"; then
  echo "bump-version.sh: the current version '$old' is not X.Y.Z; edit Cargo.toml by hand" >&2
  exit 1
fi

IFS=. read -r old_major old_minor old_patch <<EOT
$old
EOT
IFS=. read -r new_major new_minor new_patch <<EOT
$new
EOT
higher=no
if [ "$new_major" -ne "$old_major" ]; then
  [ "$new_major" -gt "$old_major" ] && higher=yes
elif [ "$new_minor" -ne "$old_minor" ]; then
  [ "$new_minor" -gt "$old_minor" ] && higher=yes
elif [ "$new_patch" -gt "$old_patch" ]; then
  higher=yes
fi
if [ "$higher" != yes ]; then
  echo "bump-version.sh: $new is not higher than the current version $old; nothing was changed" >&2
  exit 2
fi

# From the first write until success, every way out puts both files back and
# removes the temporary files. Set once, never reset.
restore=no
tmp_toml='' bak_toml='' bak_lock=''
cleanup() {
  if [ "$restore" = yes ]; then
    cat "$bak_toml" > Cargo.toml || true
    cat "$bak_lock" > Cargo.lock || true
  fi
  for f in "$tmp_toml" "$bak_toml" "$bak_lock"; do
    if [ -n "$f" ]; then
      rm -f "$f"
    fi
  done
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

tmp_toml="$(mktemp ./.Cargo.toml.new.XXXXXX)"
bak_toml="$(mktemp ./.Cargo.toml.bak.XXXXXX)"
bak_lock="$(mktemp ./.Cargo.lock.bak.XXXXXX)"
cat Cargo.toml > "$bak_toml"
cat Cargo.lock > "$bak_lock"

# Replace the quoted value of the first `version` line in [workspace.package],
# the same section rule as release-version.sh.
awk -v new="$new" '
  /^\[/ { in_section = ($0 ~ /^\[workspace\.package\][[:space:]]*$/); print; next }
  in_section && !done && /^[[:space:]]*version[[:space:]]*=/ {
    sub(/"[^"]*"/, "\"" new "\"")
    done = 1
  }
  { print }
' Cargo.toml > "$tmp_toml"

changed="$(diff Cargo.toml "$tmp_toml" | grep -c '^[<>]' || true)"
if [ "$changed" != 2 ]; then
  echo "bump-version.sh: could not change exactly one line of Cargo.toml; nothing was changed" >&2
  exit 1
fi

restore=yes
cat "$tmp_toml" > Cargo.toml

if ! "${CARGO:-cargo}" update --workspace --offline > /dev/null; then
  echo "bump-version.sh: cargo update failed. It runs offline, so it needs the crates downloaded once (run 'just setup'). Nothing was changed." >&2
  exit 1
fi

if [ "$(bash "$here/release-version.sh" Cargo.toml)" != "v$new" ]; then
  echo "bump-version.sh: Cargo.toml does not read back as v$new. Nothing was changed." >&2
  exit 1
fi
restore=no

echo "version $old -> $new"
echo "Next: commit Cargo.toml and Cargo.lock and push the commit to main first, then"
echo "  git tag -s v$new -m v$new"
echo "push the signed tag, and run deploy.yml (docs/DEPLOY.md section 8)."
