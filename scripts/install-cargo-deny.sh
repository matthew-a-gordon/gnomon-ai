#!/usr/bin/env bash
# Installs the pinned cargo-deny release for the CI workflows (ADR-0020). The
# archive must match the checksum in .github/cargo-deny.sha256 before anything
# in it runs, and a mismatch fails this script.
#
#   scripts/install-cargo-deny.sh [install directory]
#
# The directory defaults to $RUNNER_TEMP/cargo-deny, and is added to
# $GITHUB_PATH when that is set. To change the version, change VERSION here and
# the checksum file together.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=0.21.0
TARGET=x86_64-unknown-linux-musl
NAME="cargo-deny-$VERSION-$TARGET"
URL="https://github.com/EmbarkStudios/cargo-deny/releases/download/$VERSION/$NAME.tar.gz"

dest="${1:-${RUNNER_TEMP:-/tmp}/cargo-deny}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
  --output "$work/$NAME.tar.gz" "$URL"
(cd "$work" && sha256sum --check --strict "$OLDPWD/.github/cargo-deny.sha256")

mkdir -p "$dest"
tar --extract --gzip --file "$work/$NAME.tar.gz" --directory "$dest" \
  --strip-components=1 "$NAME/cargo-deny"
echo "$dest" >>"${GITHUB_PATH:-/dev/null}"
"$dest/cargo-deny" --version
