#!/usr/bin/env bash
# Builds the Python binding's abi3 wheel, installs it in a throwaway virtual
# environment, and runs the Python tests against the test database: the
# conformance cases through the wheel, and the binding's own pytest suite.
#
#   scripts/test-python.sh [extra cargo nextest arguments]
#
# Needs uv (for uvx maturin and the environment) and Docker. Set
# GNOMON_TEST_CONTAINER_PREFIX to name the container, as scripts/test.sh does.
set -euo pipefail
cd "$(dirname "$0")/.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
(cd crates/gnomon-python && uvx maturin build --release --out "$work/wheels")
uv venv --quiet "$work/venv"
uv pip install --quiet --python "$work/venv/bin/python" pytest "$work"/wheels/*.whl
GNOMON_TEST_PYTHON="$work/venv/bin/python" \
  cargo nextest run -p gnomon --test conformance_python --run-ignored only "$@"
