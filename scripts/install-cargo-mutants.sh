#!/usr/bin/env bash
# Installs the pinned cargo-mutants release for CI's mutants job (#205). The
# archive must match the checksum in .github/cargo-mutants.sha256 before
# anything in it runs, and a mismatch fails this script.
#
#   scripts/install-cargo-mutants.sh [install directory]
#
# The directory defaults to $RUNNER_TEMP/cargo-mutants, and is added to
# $GITHUB_PATH when that is set. To change the version, change VERSION here,
# the checksum file and docs/testing/mutation.md together.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=27.1.0
NAME="cargo-mutants-x86_64-unknown-linux-gnu.tar.gz"
URL="https://github.com/sourcefrog/cargo-mutants/releases/download/v$VERSION/$NAME"

dest="${1:-${RUNNER_TEMP:?name an install directory}/cargo-mutants}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
  --output "$work/$NAME" "$URL"
(cd "$work" && sha256sum --check --strict "$OLDPWD/.github/cargo-mutants.sha256")

mkdir -p "$dest"
tar --extract --gzip --file "$work/$NAME" --directory "$dest" cargo-mutants
echo "$dest" >>"${GITHUB_PATH:-/dev/null}"
# Run directly, cargo-mutants wants the subcommand name cargo would give it.
"$dest/cargo-mutants" mutants --version
