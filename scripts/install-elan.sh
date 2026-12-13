#!/usr/bin/env bash
# Installs the pinned elan release and the Lean toolchain that lean/lean-toolchain
# names, for the CI workflows (ADR-0031). Each archive must match its checksum,
# elan's in .github/elan.sha256 and the toolchain's in
# .github/lean-toolchain.sha256, before anything in it is extracted or runs, and
# a mismatch fails this script, because mise.lock
# records no checksum for the Lean toolchain (ADR-0031).
#
#   scripts/install-elan.sh
#
# elan goes into $ELAN_HOME, by default ~/.elan, and its bin directory is added
# to $GITHUB_PATH when that is set. The toolchain archive is kept in
# $LEAN_ARCHIVE_DIR, by default ~/.cache/gnomon-lean, which the CI workflows
# cache. When the archive is already there, as after the cache is restored, it
# is not downloaded again, but it is checked and unpacked on every run, so every
# file of the toolchain comes from an archive this run checked. elan itself
# downloads nothing.
#
# To change the elan version, change VERSION here and .github/elan.sha256
# together. A new lean/lean-toolchain pin changes .github/lean-toolchain.sha256
# with it, to the SHA-256 digest GitHub records for the release's
# lean-<version>-linux.tar.zst asset.
set -euo pipefail
archives="$(realpath -m "${LEAN_ARCHIVE_DIR:-$HOME/.cache/gnomon-lean}")"
cd "$(dirname "$0")/.."

VERSION=4.5.0
TARGET=x86_64-unknown-linux-gnu
NAME="elan-$TARGET"
URL="https://github.com/leanprover/elan/releases/download/v$VERSION/$NAME.tar.gz"

export ELAN_HOME="${ELAN_HOME:-$HOME/.elan}"
toolchain="$(cat lean/lean-toolchain)"
if [[ ! "$toolchain" =~ ^leanprover/lean4:v([0-9]+\.[0-9]+\.[0-9]+)$ ]]; then
  echo "install-elan: lean/lean-toolchain pins $toolchain, not a leanprover/lean4 release" >&2
  exit 1
fi
LEAN="lean-${BASH_REMATCH[1]}-linux"
LEAN_URL="https://github.com/leanprover/lean4/releases/download/v${BASH_REMATCH[1]}/$LEAN.tar.zst"
# Where elan looks for the toolchain: the pin with / as -- and : as ---.
slug="${toolchain//\//--}"
dir="$ELAN_HOME/toolchains/${slug//:/---}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
  --output "$work/$NAME.tar.gz" "$URL"
(cd "$work" && sha256sum --check --strict "$OLDPWD/.github/elan.sha256")

named="$(awk '{ print $2 }' .github/lean-toolchain.sha256)"
if [ "$named" != "$LEAN.tar.zst" ]; then
  echo "install-elan: .github/lean-toolchain.sha256 names $named, but lean/lean-toolchain" \
    "pins $toolchain: change them together" >&2
  exit 1
fi
if [ -f "$archives/$LEAN.tar.zst" ]; then
  ln -s "$archives/$LEAN.tar.zst" "$work/$LEAN.tar.zst"
else
  curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
    --output "$work/$LEAN.tar.zst" "$LEAN_URL"
fi
(cd "$work" && sha256sum --check --strict "$OLDPWD/.github/lean-toolchain.sha256")
if [ ! -f "$archives/$LEAN.tar.zst" ]; then
  # Through a temporary name, so an interrupted copy leaves no archive.
  mkdir -p "$archives"
  mv "$work/$LEAN.tar.zst" "$archives/$LEAN.tar.zst.part"
  mv "$archives/$LEAN.tar.zst.part" "$archives/$LEAN.tar.zst"
fi

tar --extract --gzip --file "$work/$NAME.tar.gz" --directory "$work" elan-init
"$work/elan-init" -y --no-modify-path --default-toolchain none
echo "$ELAN_HOME/bin" >>"${GITHUB_PATH:-/dev/null}"

rm -rf "$dir" "$dir.part"
mkdir -p "$dir.part"
tar --extract --zstd --file "$archives/$LEAN.tar.zst" --directory "$dir.part" \
  --strip-components=1
mv "$dir.part" "$dir"

"$ELAN_HOME/bin/elan" --version
(cd lean && "$ELAN_HOME/bin/lean" --version)
