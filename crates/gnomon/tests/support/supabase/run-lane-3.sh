#!/usr/bin/env bash
# Test lane 3 (ADR-0020): the Supabase CLI local stack.
#
#   crates/gnomon/tests/support/supabase/run-lane-3.sh [extra cargo nextest arguments]
#
# 1. Copies gnomon's migration files into the CLI project in this directory
#    under timestamped names, `<version>_gnomon_<name>.sql`, as a consumer
#    does, so `supabase start` applies them to the stack's `postgres`
#    database as `postgres`.
# 2. Runs the lane 3 tests: the CLI's migration history, and that PostgREST
#    reaches no gnomon table or function and exposes no schema that holds
#    what the files created.
# 3. Stops the stack, and only this stack, whether the run passed or not.
#
# The stack is named gnomon-t3 and uses ports 30030 to 30039 only, so it never
# touches another project's stack. The block lies below Linux's range for
# outgoing connections (32768 to 60999 by default), so an outgoing connection
# cannot take one of its ports between the check below and the bind (#138).
# Needs Docker, npx and ss.
#
# Before it starts anything the script stops if a socket holds a port of the
# block, in any state, or if a container of the stack exists, running or not.
# It then touches nothing, since what it found is not its own. LANE_BLOCK_WAIT
# (default 90) is the seconds to wait for a closing connection to release a
# port before it stops. LANE_PREFLIGHT_ONLY=1 stops after the checks, with
# status 0 if they pass.
set -euo pipefail
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"

project=gnomon-t3
workdir=crates/gnomon/tests/support/supabase
cli=(npx --yes supabase@3.2.0)

first_port=30030
last_port=30039
block="( sport >= :$first_port and sport <= :$last_port )"
block_wait=${LANE_BLOCK_WAIT:-90}

# A container of the stack that exists, stopped or not, is not this run's.
# Stopping it here could end another worker's stack.
if docker ps -a --filter "name=$project" --format '{{.Names}}' | grep -q .; then
  docker ps -a --filter "name=$project" --format '{{.Names}} {{.Status}}' >&2
  echo "containers of the $project stack already exist; wait for their owner, or remove them if they are yours" >&2
  exit 1
fi

# Every state counts: a connection that holds a port stops the bind as a
# listener does. A listener stays until its owner stops it, so it stops the
# script at once. A closing connection goes within a minute, so wait for it.
if ss -Htln "$block" | grep -q .; then
  ss -Htln "$block" >&2
  echo "a port in $first_port to $last_port is in use; lane 3 needs the block free" >&2
  exit 1
fi
waited=0
while ss -Htan "$block" | grep -q .; do
  if [ "$waited" -ge "$block_wait" ]; then
    ss -Htan "$block" >&2
    echo "a port in $first_port to $last_port is in use; lane 3 needs the block free" >&2
    exit 1
  fi
  sleep 1
  waited=$((waited + 1))
done

if [ "${LANE_PREFLIGHT_ONLY:-}" = 1 ]; then
  exit 0
fi

stop() {
  "${cli[@]}" stop --workdir "$workdir" --project-id "$project" --no-backup >/dev/null 2>&1 || true
  rm -rf "$workdir/supabase/migrations"
}
trap stop EXIT

rm -rf "$workdir/supabase/migrations"
mkdir -p "$workdir/supabase/migrations"
n=0
for file in crates/gnomon/migrations/*.sql; do
  n=$((n + 1))
  cp "$file" "$workdir/supabase/migrations/$(printf '20250101%06d' "$n")_gnomon_$(basename "$file")"
done
"${cli[@]}" start --workdir "$workdir"

export GNOMON_TEST_DATABASE_URL=postgres://supabase_admin:postgres@127.0.0.1:30032/postgres
export GNOMON_TEST_MIGRATION_ROLE=postgres
export GNOMON_TEST_MIGRATION_PASSWORD=postgres
export GNOMON_TEST_SUPABASE_API_URL=http://127.0.0.1:30031

echo "== lane 3: the CLI stack and PostgREST"
cargo nextest run --workspace --test supabase_cli --run-ignored only "$@"
