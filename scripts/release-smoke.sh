#!/usr/bin/env bash
# Usage: release-smoke.sh <binary> <web/dist> <version-without-v> <commit>
# Starts the built hub on loopback and checks that it reports the version and
# commit and serves the UI: `/` and every file under assets/ must equal the
# file in web/dist. A binary built without web/dist answers 404 and fails.
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: release-smoke.sh <binary> <web/dist> <version> <commit>" >&2
  exit 2
fi
bin="$(realpath "$1")"
dist="$(realpath "$2")"
version="$3"
commit="$4"

main_addr="127.0.0.1:18580"
admin_addr="127.0.0.1:18581"

work="$(mktemp -d)"
pid=""
cleanup() {
  if [ -n "$pid" ]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

cat >"$work/hub.toml" <<TOML
[server]
listen = "$main_addr"
admin_listen = "$admin_addr"

[storage]
database = "$work/hub.sqlite3"
TOML

get() {
  curl --fail --silent --show-error --max-time 5 "$@"
}

unset NINJA_ADMIN_HUB_READ_TOKEN_SHA256
"$bin" --config "$work/hub.toml" --check

"$bin" --config "$work/hub.toml" >"$work/hub.log" 2>&1 &
pid=$!

ready=""
for _ in $(seq 1 60); do
  if ready="$(get "http://$main_addr/readyz" 2>/dev/null)"; then
    break
  fi
  ready=""
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "::error::the hub exited early"
    cat "$work/hub.log"
    exit 1
  fi
  sleep 0.5
done
if [ -z "$ready" ]; then
  echo "::error::the hub did not answer /readyz within 30 seconds"
  cat "$work/hub.log"
  exit 1
fi

case "$ready" in
  *"\"version\":\"$version\""*) ;;
  *) echo "::error::/readyz does not show version $version"; exit 1 ;;
esac
case "$ready" in
  *"\"commit\":\"$commit\""*) ;;
  *) echo "::error::/readyz does not show commit $commit"; exit 1 ;;
esac

get -o "$work/index.html" "http://$main_addr/" || {
  echo "::error::the hub does not serve the UI at /"
  exit 1
}
cmp "$work/index.html" "$dist/index.html" || {
  echo "::error::/ differs from web/dist/index.html"
  exit 1
}

count=0
if [ -d "$dist/assets" ]; then
  while IFS= read -r -d '' file; do
    rel="${file#"$dist"/}"
    get -o "$work/asset" "http://$main_addr/$rel" || {
      echo "::error::the hub does not serve /$rel"
      exit 1
    }
    cmp "$work/asset" "$file" || {
      echo "::error::/$rel differs from web/dist"
      exit 1
    }
    count=$((count + 1))
  done < <(find "$dist/assets" -type f -print0)
fi
echo "the hub serves the UI: index.html and $count asset files match web/dist"
