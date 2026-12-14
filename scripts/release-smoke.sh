#!/usr/bin/env bash
# Start the built hub on loopback and check that it reports the release and
# serves the embedded UI byte for byte.
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: release-smoke.sh <binary> <web/dist> <version> <commit>" >&2
  exit 2
fi

bin="$(realpath "$1")"
dist="$(realpath "$2")"
version="$3"
commit="$4"
listen="127.0.0.1:18580"
admin="127.0.0.1:18581"

tmp="$(mktemp -d)"
pid=""
cleanup() {
  if [ -n "$pid" ]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT

cat >"$tmp/hub.toml" <<EOF
[server]
listen = "$listen"
admin_listen = "$admin"

[storage]
database = "$tmp/hub.db"
EOF

unset NINJA_ADMIN_HUB_READ_TOKEN_SHA256
"$bin" --config "$tmp/hub.toml" --check

"$bin" --config "$tmp/hub.toml" >"$tmp/hub.log" 2>&1 &
pid=$!

fetch() {
  curl --fail --silent --show-error --max-time 5 "$@"
}

ready=""
for _ in $(seq 1 60); do
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "::error::the hub exited before it was ready"
    cat "$tmp/hub.log"
    exit 1
  fi
  if ready="$(fetch "http://$listen/readyz" 2>/dev/null)"; then
    break
  fi
  ready=""
  sleep 0.5
done

if [ -z "$ready" ]; then
  echo "::error::the hub did not answer /readyz"
  cat "$tmp/hub.log"
  exit 1
fi

case "$ready" in
  *"\"version\":\"$version\""*) ;;
  *) echo "::error::/readyz does not report version $version: $ready"; exit 1 ;;
esac
case "$ready" in
  *"\"commit\":\"$commit\""*) ;;
  *) echo "::error::/readyz does not report commit $commit: $ready"; exit 1 ;;
esac

fetch "http://$listen/" -o "$tmp/index.html"
if ! cmp -s "$tmp/index.html" "$dist/index.html"; then
  echo "::error::/ is not web/dist/index.html"
  exit 1
fi

count=0
if [ -d "$dist/assets" ]; then
  while IFS= read -r -d '' file; do
    rel="${file#"$dist"/}"
    fetch "http://$listen/$rel" -o "$tmp/asset"
    if ! cmp -s "$tmp/asset" "$file"; then
      echo "::error::/$rel differs from web/dist/$rel"
      exit 1
    fi
    count=$((count + 1))
  done < <(find "$dist/assets" -type f -print0)
fi

echo "smoke ok: $version ($commit), index.html and $count assets served"
