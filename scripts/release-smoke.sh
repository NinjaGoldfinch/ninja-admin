#!/usr/bin/env bash
# Start the built hub on loopback and check that it reports the release and
# serves the embedded UI byte for byte, with its security headers.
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

# Whether the header dump in $1 holds the header $2 with exactly the value $3.
# The name is matched without regard to case, the value exactly, and a carriage
# return at the line end is ignored.
has_header() {
  tr -d '\r' <"$1" | NAME="$2" VALUE="$3" awk '
    BEGIN { name = tolower(ENVIRON["NAME"]); value = ENVIRON["VALUE"]; found = 0 }
    {
      i = index($0, ":")
      if (i == 0 || tolower(substr($0, 1, i - 1)) != name) next
      v = substr($0, i + 1)
      sub(/^[ \t]+/, "", v)
      sub(/[ \t]+$/, "", v)
      if (v == value) found = 1
    }
    END { exit found ? 0 : 1 }'
}

fetch "http://$listen/" -D "$tmp/index.headers" -o "$tmp/index.html"
if ! cmp -s "$tmp/index.html" "$dist/index.html"; then
  echo "::error::/ is not web/dist/index.html"
  exit 1
fi

csp="default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
has_header "$tmp/index.headers" Content-Security-Policy "$csp" || { echo "::error::/ lacks Content-Security-Policy"; exit 1; }
has_header "$tmp/index.headers" X-Frame-Options DENY || { echo "::error::/ lacks X-Frame-Options"; exit 1; }
has_header "$tmp/index.headers" Referrer-Policy no-referrer || { echo "::error::/ lacks Referrer-Policy"; exit 1; }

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

echo "smoke ok: $version ($commit), index.html and $count assets served, security headers present"
