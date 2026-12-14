#!/usr/bin/env bash
# Regenerates .cargo/coverage-map.json, the map from each Rust source file and
# each SQL function to the test files that execute it (#204, #214, ADR-0027).
# docs/testing/mutation.md says when to run it.
#
#   scripts/coverage-map.sh [nextest arguments, such as a filter for a trial]
#
# It runs the suite of the mutated crates once under `cargo llvm-cov nextest`,
# on the default image, so it needs Docker as the suite does. nextest runs each
# test binary through scripts/coverage-runner.sh, which keeps one coverage
# profile per binary. The script then exports each binary's profile with
# llvm-cov, names the export after the binary's source file, and hands the
# exports to scripts/coverage-map.py. It needs cargo-llvm-cov and the
# llvm-tools-preview component of the pinned toolchain. Builds go to
# target/llvm-cov-target, and the profiles and exports to target/coverage-map.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

export TMPDIR="$PWD/target/tmp"
work="$PWD/target/coverage-map"
rm -rf "$work"
mkdir -p "$TMPDIR" "$work/profiles" "$work/exports"

host=$(rustc -vV | sed -n 's/^host: //p')
llvm="$(rustc --print sysroot)/lib/rustlib/$host/bin"
for tool in llvm-profdata llvm-cov; do
  [ -x "$llvm/$tool" ] || { echo "coverage-map: no $tool; run: rustup component add llvm-tools-preview" >&2; exit 1; }
done

# Not GNOMON_*: the server reads every GNOMON_ variable as configuration.
export COVERAGE_MAP_PROFILES="$work/profiles"
export "CARGO_TARGET_$(echo "$host" | tr 'a-z-' 'A-Z_')_RUNNER=$PWD/scripts/coverage-runner.sh"
tests=0
# The crates mutation testing mutates, which CRATES in scripts/mutation_scope.py
# lists (ADR-0027).
cargo llvm-cov nextest --no-report --no-fail-fast \
  --package gnomon --package gnomon-server --package gnomon-model "$@" || tests=$?

# Each test binary's nextest ID and its source file, from Cargo's metadata.
cargo metadata --format-version 1 --no-deps | python3 -c '
import json, sys
from pathlib import Path
meta = json.load(sys.stdin)
root = Path(meta["workspace_root"])
for package in meta["packages"]:
    for target in package["targets"]:
        package_name, kind, name = package["name"], target["kind"][0], target["name"]
        binary_id = {"lib": package_name, "test": package_name + "::" + name, "bin": package_name + "::bin/" + name}.get(kind)
        if binary_id:
            print(binary_id, Path(target["src_path"]).relative_to(root).as_posix(), sep="\t")
' > "$work/targets.tsv"

# A test may start the server binary, whose profile lands beside the test's
# own, so every export reads the server binary's coverage mapping too.
server=target/llvm-cov-target/debug/gnomon
objects=()
[ -x "$server" ] && objects=(-object "$server")

for profile in "$work"/profiles/*/; do
  id=$(cat "$profile/id")
  source=$(awk -F '\t' -v id="$id" '$1 == id { print $2 }' "$work/targets.tsv")
  [ -n "$source" ] || { echo "coverage-map: no source file for test binary $id" >&2; exit 1; }
  "$llvm/llvm-profdata" merge -sparse "$profile"/*.profraw -o "$profile/merged.profdata"
  mkdir -p "$(dirname "$work/exports/$source")"
  # lcov, for the lines each binary ran: the SQL part of the map follows the
  # Rust lines that name each function. The dependencies' files are left out.
  "$llvm/llvm-cov" export -format=lcov -skip-functions -instr-profile="$profile/merged.profdata" \
    -ignore-filename-regex='/(\.cargo|\.rustup|rustc)/' \
    "$(cat "$profile/binary")" "${objects[@]}" > "$work/exports/$source.lcov"
done

python3 scripts/coverage-map.py --exports "$work/exports"

# A failed test still executed code up to its failure, so the map is written,
# but a failing test file may map to fewer source files than it should.
if [ "$tests" -ne 0 ]; then
  echo "coverage-map: the map is written, but tests failed (cargo llvm-cov exited $tests); see the run above" >&2
  exit "$tests"
fi
