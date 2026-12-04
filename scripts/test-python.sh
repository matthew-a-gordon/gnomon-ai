#!/usr/bin/env bash
# Builds the Python binding's abi3 wheel, installs it in a throwaway virtual
# environment, and checks and tests it:
#
#   1. The checked-in stub, python/gnomon/_gnomon.pyi, is what
#      `maturin generate-stubs` writes (ADR-0016). A drift fails the script.
#   2. mypy's stubtest compares the stub with the installed module, and the
#      stub tests (tests/test_stubs.py) check that no function returns Any.
#   3. The conformance cases and the binding's pytest suite run against the
#      test database.
#
#   scripts/test-python.sh [stubs | extra cargo nextest arguments]
#
# `stubs` runs steps 1 and 2 only, which need no database and no Docker. To
# update the stub after a change to the binding, run
#
#   scripts/test-python.sh update-stubs
#
# and commit it. Needs uv (for uvx maturin and the environment) and, for step
# 3, Docker. Set GNOMON_TEST_CONTAINER_PREFIX to name the container, as
# scripts/test.sh does.
set -euo pipefail
cd "$(dirname "$0")/.."
crate=crates/gnomon-python
stub="$crate/python/gnomon/_gnomon.pyi"
# The version of mypy that stubtest comes from. A bump can change what
# stubtest reports, so it is pinned and moved on purpose.
mypy=2.4.1
mode=${1:-}
case "$mode" in
  stubs | update-stubs) shift ;;
  *) mode= ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The stub PyO3 generates. The abi3-py312 feature sets the Python version the
# stub is written for, whichever interpreter runs maturin.
(cd "$crate" && uvx maturin generate-stubs --quiet --out "$work/stubs")
if [[ $mode == update-stubs ]]; then
  cp "$work/stubs/gnomon/_gnomon.pyi" "$stub"
  echo "updated $stub"
  exit 0
fi
if ! diff -u "$stub" "$work/stubs/gnomon/_gnomon.pyi"; then
  echo "$stub is out of date: run 'scripts/test-python.sh update-stubs' and commit it" >&2
  exit 1
fi

(cd "$crate" && uvx maturin build --release --out "$work/wheels")
uv venv --quiet "$work/venv"
uv pip install --quiet --python "$work/venv/bin/python" pytest "mypy==$mypy" "$work"/wheels/*.whl

# stubtest imports the module, and reports a name the stub lacks, a name the
# module lacks, and an argument that differs. Nothing is allowlisted.
"$work/venv/bin/python" -m mypy.stubtest gnomon
"$work/venv/bin/python" -m pytest -q -p no:cacheprovider "$crate/tests/test_stubs.py"
[[ $mode == stubs ]] && exit 0

GNOMON_TEST_PYTHON="$work/venv/bin/python" \
  cargo nextest run -p gnomon --test conformance_python --run-ignored only "$@"
