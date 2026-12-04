#!/usr/bin/env bash
# Smoke test of a built `gnomon` server binary (#69).
#
#   scripts/smoke/server.sh <gnomon binary> <version> [<database url>]
#
# Checks `gnomon --version`. Given a database, it makes a worker issuer with a
# fresh Ed25519 key, starts `gnomon serve` with the API alone, waits for
# /readyz, mints a worker token with `gnomon token mint-worker` and calls
# POST /v1/run_queue on an empty queue. Needs openssl and curl.
set -euo pipefail
binary=${1:?the gnomon binary}
version=${2:?the expected version}
database_url=${3:-}

line=$("$binary" --version)
echo "$line"
case "$line" in
  "gnomon $version (gnomon.schema_version "*" to "*")") ;;
  *) echo "expected gnomon $version and its schema versions" >&2; exit 1 ;;
esac
if [ -z "$database_url" ]; then
  echo "no database: version only"
  exit 0
fi

work=$(mktemp -d)
server=
cleanup() {
  [ -n "$server" ] && kill "$server" 2>/dev/null && wait "$server" 2>/dev/null
  rm -rf "$work"
}
trap cleanup EXIT

openssl genpkey -algorithm ed25519 -out "$work/worker.pem" 2>/dev/null
openssl pkey -in "$work/worker.pem" -pubout -out "$work/worker.pub"
model='{ adapter = "openai", base_url = "http://127.0.0.1:1/v1", model = "none" }'
cat >"$work/gnomon.toml" <<EOF
[models]
main = $model
small = $model

[server]
listen = "127.0.0.1:0"
# The smoke database has no TLS.
database_tls = "plaintext"

[[issuers]]
iss = "https://gnomon.smoke/worker"
worker = true
audiences = ["gnomon-queue"]
algorithms = ["EdDSA"]
typ = "gnomon-worker+jwt"

[[issuers.public_keys]]
kid = "smoke"
pem = """
$(cat "$work/worker.pub")
"""
EOF

GNOMON_DATABASE_URL="$database_url" "$binary" serve --config "$work/gnomon.toml" --no-mcp --no-worker \
  2>"$work/log" &
server=$!
base=
for _ in $(seq 100); do
  base=$(sed -n 's/.*listening on \(http:\/\/[^ ]*\).*/\1/p' "$work/log" | head -1)
  [ -n "$base" ] && break
  kill -0 "$server" 2>/dev/null || { cat "$work/log" >&2; exit 1; }
  sleep 0.1
done
[ -n "$base" ] || { echo "the server did not listen" >&2; cat "$work/log" >&2; exit 1; }
curl -fsS "$base/readyz"
echo

tenant=6f1d3a52-9c1e-4c0b-8f0e-2d5b7c9a1e44
token=$(GNOMON_WORKER_SIGNING_KEY="$(cat "$work/worker.pem")" \
  "$binary" token mint-worker --config "$work/gnomon.toml" --tenant "$tenant" --scope smoke)
echo "run_queue:"
curl -fsS -X POST "$base/v1/run_queue" \
  -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
  -d "{\"tenant\": \"$tenant\"}"
echo
