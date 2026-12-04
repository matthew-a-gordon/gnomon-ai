#!/usr/bin/env bash
# Sets the one release version (#69) everywhere it is written: the workspace
# in Cargo.toml (every crate takes it, and maturin gives it to the wheel), the
# npm package (napi-rs copies it into each platform package), and Cargo.lock.
# crates/gnomon/tests/release.rs fails when they disagree.
#
#   scripts/set-version.sh 0.2.0
#
# Then commit, and tag the commit v0.2.0: the release workflow refuses a tag
# that does not name this version.
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?give the version, such as 0.2.0}
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "not a semantic version: $version" >&2
  exit 1
fi
# The first `version = ` line of Cargo.toml is the workspace's.
sed -i.bak "0,/^version = \".*\"$/s//version = \"$version\"/" Cargo.toml && rm Cargo.toml.bak
# The package's own `"version"` line, the second line of the file.
sed -i.bak "0,/^  \"version\": \".*\",$/s//  \"version\": \"$version\",/" crates/gnomon-node/package.json
rm crates/gnomon-node/package.json.bak
cargo update --workspace --quiet
git diff --stat
