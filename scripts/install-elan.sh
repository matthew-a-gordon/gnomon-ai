#!/usr/bin/env bash
# Installs the pinned elan release and the Lean toolchain that lean/lean-toolchain
# names, for the CI workflows (ADR-0031). The archive must match the checksum in
# .github/elan.sha256 before anything in it runs, and a mismatch fails this
# script, as scripts/install-cargo-deny.sh does for cargo-deny (ADR-0020).
#
#   scripts/install-elan.sh
#
# elan goes into $ELAN_HOME, by default ~/.elan, and its bin directory is added
# to $GITHUB_PATH when that is set. When the toolchain is already in
# $ELAN_HOME/toolchains, as after the lean job's cache is restored, elan
# downloads nothing. To change the version, change VERSION here and the
# checksum file together.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=4.5.0
TARGET=x86_64-unknown-linux-gnu
NAME="elan-$TARGET"
URL="https://github.com/leanprover/elan/releases/download/v$VERSION/$NAME.tar.gz"

export ELAN_HOME="${ELAN_HOME:-$HOME/.elan}"
toolchain="$(cat lean/lean-toolchain)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
  --output "$work/$NAME.tar.gz" "$URL"
(cd "$work" && sha256sum --check --strict "$OLDPWD/.github/elan.sha256")

tar --extract --gzip --file "$work/$NAME.tar.gz" --directory "$work" elan-init
"$work/elan-init" -y --no-modify-path --default-toolchain none
echo "$ELAN_HOME/bin" >>"${GITHUB_PATH:-/dev/null}"

"$ELAN_HOME/bin/elan" toolchain install "$toolchain"
"$ELAN_HOME/bin/elan" --version
(cd lean && "$ELAN_HOME/bin/lean" --version)
