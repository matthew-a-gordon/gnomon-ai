#!/usr/bin/env bash
# PROTOTYPE, throwaway. Times one SQL mutant of a migration file end to end.
# Question: can a script test one SQL mutant in under ~2 minutes?
#
# Usage: prototype/sql-mutants/run.sh <label> <file> <sed-expr> <test-binary>
#   e.g. run.sh drop-tenant crates/gnomon/migrations/0004_search.sql \
#        '1763s/t.tenant_id = p_tenant_id and //' vector_search
# <test-binary> ALL runs every test file of the gnomon crate.
# An empty <sed-expr> times the unmutated tree (the baseline).
#
# Prints: build seconds, first test run (template build + tests), second test
# run (template cached), and pass/fail counts. Reverts the file at the end.
set -uo pipefail
label=$1 file=$2 expr=$3 bin=$4
cd "$(git rev-parse --show-toplevel)"
export TMPDIR=$PWD/target/tmp; mkdir -p "$TMPDIR"
export GNOMON_TEST_CONTAINER_PREFIX=gnomon-mut
# Keep one container across mutants so container start is not counted.
export GNOMON_TEST_IDLE_SECONDS=900
sel="--test $bin"; [ "$bin" = ALL ] && sel=""
log=target/sql-mutants/$label; mkdir -p "$log"

cp "$file" "$log/orig.sql"
trap 'cp "$log/orig.sql" "$file"' EXIT
if [ -n "$expr" ]; then
  sed -i "$expr" "$file"
  if cmp -s "$file" "$log/orig.sql"; then echo "$label: sed changed nothing"; exit 2; fi
  diff "$log/orig.sql" "$file" > "$log/mutation.diff"
fi

now() { date +%s.%N; }
t0=$(now)
cargo nextest run -p gnomon $sel --no-run > "$log/build.log" 2>&1 || { echo "$label: build failed"; exit 3; }
t1=$(now)
cargo nextest run -p gnomon $sel --no-fail-fast > "$log/run1.log" 2>&1; rc1=$?
t2=$(now)
if [ -n "${ONE_RUN:-}" ]; then : > "$log/run2.log"; rc2=-; else
cargo nextest run -p gnomon $sel --no-fail-fast > "$log/run2.log" 2>&1; rc2=$?
fi
t3=$(now)

summary() { grep -E '^\s+Summary' "$1" | sed 's/^ *//'; }
printf '%s build=%.1fs run1(template+tests)=%.1fs run2(tests)=%.1fs template~=%.1fs rc=%s/%s\n' \
  "$label" "$(echo "$t1-$t0" | bc)" "$(echo "$t2-$t1" | bc)" "$(echo "$t3-$t2" | bc)" \
  "$(echo "($t2-$t1)-($t3-$t2)" | bc)" "$rc1" "$rc2"
echo "  $(summary "$log/run1.log")"
grep -E '^\s+(FAIL|SIGSEGV|TIMEOUT) ' "$log/run1.log" | sort -u | head -5 | sed 's/^ */  /'; true
