#!/bin/sh
# The target runner scripts/coverage-map.sh gives nextest (#204). nextest runs
# every test binary through it, with the binary as $1 and the binary's ID in
# NEXTEST_BINARY_ID (`gnomon::embed`, `gnomon`, `gnomon-server::bin/gnomon`).
# It sends each binary's coverage profile to a directory of its own, so that
# each test file gets an export of what it alone executed. `%8m` merges the
# profiles of every process of one binary into at most 8 files; a process the
# test starts, such as the server binary, writes its own beside them.
set -eu
dir="$COVERAGE_MAP_PROFILES/$(printf '%s' "$NEXTEST_BINARY_ID" | tr '/:' '__')"
mkdir -p "$dir"
printf '%s\n' "$NEXTEST_BINARY_ID" > "$dir/id"
printf '%s\n' "$1" > "$dir/binary"
LLVM_PROFILE_FILE="$dir/%8m.profraw" exec "$@"
