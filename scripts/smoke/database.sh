#!/usr/bin/env bash
# Starts or stops the smoke tests' database (#69): pgvector/pgvector:pg17 with
# gnomon's migration files applied as a deployment applies them (ADR-0006),
# each in one transaction, and a login role that may switch to the caller
# roles, as crates/gnomon/tests/support does.
#
#   scripts/smoke/database.sh start   prints the login role's connection string
#   scripts/smoke/database.sh stop
#   scripts/smoke/database.sh setup   sets up a server that is already running,
#                                     through the command in SMOKE_PSQL (a
#                                     superuser's psql, such as on macOS)
#
# The container is named $GNOMON_TEST_CONTAINER_PREFIX-smoke (prefix default
# gnomon-smoke), publishes 5432 on 127.0.0.1 only, on a port Docker picks, and
# keeps its data on a tmpfs. A smoke container on Linux reaches it with
# --network host.
set -euo pipefail
cd "$(dirname "$0")/../.."
name="${GNOMON_TEST_CONTAINER_PREFIX:-gnomon-smoke}-smoke"
image=${SMOKE_DATABASE_IMAGE:-pgvector/pgvector:pg17}

# The roles a deployment makes once, then every migration file in order.
setup() {
  psql <<'SQL' >/dev/null
create role authenticated nologin noinherit;
create role gnomon_worker nologin noinherit nobypassrls;
create role gnomon_smoke login noinherit password 'gnomon-smoke';
grant authenticated, gnomon_worker to gnomon_smoke;
SQL
  for file in crates/gnomon/migrations/*.sql; do
    psql --single-transaction <"$file" >/dev/null
  done
}

case "${1:-}" in
  stop)
    docker rm -f "$name" >/dev/null 2>&1 || true
    exit 0
    ;;
  setup)
    # shellcheck disable=SC2086 # SMOKE_PSQL is a command with its arguments
    psql() { ${SMOKE_PSQL:?the psql command} -q -v ON_ERROR_STOP=1 "$@"; }
    setup
    exit 0
    ;;
  start) ;;
  *) echo "usage: $0 start|stop|setup" >&2; exit 2 ;;
esac

docker run -d --rm --name "$name" \
  -e POSTGRES_PASSWORD=smoke -p 127.0.0.1::5432 --tmpfs /var/lib/postgresql/data \
  "$image" >/dev/null
for _ in $(seq 60); do
  docker exec "$name" pg_isready -q -U postgres -h 127.0.0.1 2>/dev/null && break
  sleep 1
done
psql() { docker exec -i "$name" psql -q -v ON_ERROR_STOP=1 -U postgres -h 127.0.0.1 -d postgres "$@"; }
setup

port=$(docker port "$name" 5432/tcp | head -1 | sed 's/.*://')
echo "postgres://gnomon_smoke:gnomon-smoke@127.0.0.1:$port/postgres"
