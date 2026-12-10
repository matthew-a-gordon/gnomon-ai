#!/usr/bin/env bash
# Smoke test of the server's container image (#69).
#
#   scripts/smoke/image.sh <image> <version> <database url>
#
# Checks `gnomon --version` in the image and that the image holds the root
# LICENSE and THIRD-PARTY-NOTICES, then runs `serve` on the host's network with the image's own
# listen address (0.0.0.0:8080) and waits for GET /readyz to answer 200,
# which needs the database and its schema. Set SMOKE_IMAGE_PORT to listen
# elsewhere when 8080 is taken on this machine.
set -euo pipefail
image=${1:?the image}
version=${2:?the expected version}
database_url=${3:?the database url}
port=${SMOKE_IMAGE_PORT:-8080}

line=$(docker run --rm "$image" --version)
echo "$line"
case "$line" in
  "gnomon $version (gnomon.schema_version "*) ;;
  *) echo "expected gnomon $version" >&2; exit 1 ;;
esac

work=$(mktemp -d)
name="gnomon-smoke-image-$$"
trap 'docker rm -f "$name" >/dev/null 2>&1; rm -rf "$work"' EXIT

# Every artifact carries the root LICENSE and THIRD-PARTY-NOTICES
# (docs/releasing.md).
root="$(dirname "$0")/../.."
docker create --name "$name" "$image" >/dev/null
for file in LICENSE THIRD-PARTY-NOTICES; do
  docker cp "$name:/usr/share/doc/gnomon/$file" "$work/$file" >/dev/null
  cmp -s "$work/$file" "$root/$file" ||
    { echo "the image does not hold the repository's $file" >&2; exit 1; }
done
docker rm "$name" >/dev/null
echo "the image holds LICENSE and THIRD-PARTY-NOTICES"

model='{ adapter = "openai", base_url = "http://127.0.0.1:1/v1", model = "none" }'
printf '[models]\nmain = %s\nsmall = %s\n' "$model" "$model" >"$work/gnomon.toml"
chmod 644 "$work/gnomon.toml"

listen=()
[ "$port" = 8080 ] || listen=(-e "GNOMON_SERVER__LISTEN=0.0.0.0:$port")
docker run -d --name "$name" --network host "${listen[@]}" \
  -e GNOMON_DATABASE_URL="$database_url" -e GNOMON_SERVER__DATABASE_TLS=plaintext \
  -v "$work/gnomon.toml:/etc/gnomon/gnomon.toml:ro" \
  "$image" serve --config /etc/gnomon/gnomon.toml --no-mcp --no-worker >/dev/null
for _ in $(seq 100); do
  if curl -fsS "http://127.0.0.1:$port/readyz" 2>/dev/null; then
    echo
    docker logs "$name" 2>&1 | grep -q "listening on http://0.0.0.0:$port" ||
      { echo "the server did not listen on 0.0.0.0:$port" >&2; docker logs "$name" >&2; exit 1; }
    echo "the image serves on 0.0.0.0:$port"
    exit 0
  fi
  sleep 0.2
done
echo "the image never became ready" >&2
docker logs "$name" >&2
exit 1
