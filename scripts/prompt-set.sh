#!/usr/bin/env bash
# Runs the prompt set against live models (#47, docs/testing/prompt-set.md).
#
# The key is read from the file named by GNOMON_PROMPT_SET_ENV_FILE (default
# .env) inside this script's own shell, so the caller's environment and shell
# history never hold it, and nothing here prints it.
#
#   scripts/prompt-set.sh                 # run the four sections, then report
#   scripts/prompt-set.sh section valid_time
#
# Docker is needed, as for the other database suites.
set -euo pipefail

env_file="${GNOMON_PROMPT_SET_ENV_FILE:-.env}"
if [ ! -f "$env_file" ]; then
    echo "no key file at $env_file: set GNOMON_PROMPT_SET_ENV_FILE" >&2
    exit 2
fi
set -a
# shellcheck disable=SC1090
. "$env_file"
set +a
: "${OPENROUTER_API_KEY:?OPENROUTER_API_KEY is not set in the key file}"

run() {
    cargo nextest run -p gnomon --features prompt-set --test prompt_set "$@"
}

if [ "${1:-}" = "section" ]; then
    run -E "test($2)"
else
    run -E 'test(valid_time) | test(resolution) | test(contradiction) | test(relation)'
    run -E 'test(report)'
fi
