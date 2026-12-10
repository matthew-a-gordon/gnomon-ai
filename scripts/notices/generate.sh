#!/usr/bin/env bash
# Writes THIRD-PARTY-NOTICES, the licences of the code that gnomon's artifacts
# contain but did not write: every Rust crate compiled into them, which
# cargo-about reads from Cargo.lock, and the Leiden code vendored in
# crates/gnomon/src/leiden. The wheel ships a copy beside pyproject.toml, so
# the script writes crates/gnomon-python/THIRD-PARTY-NOTICES too.
#
#   scripts/notices/generate.sh          write both files
#   scripts/notices/generate.sh --check  fail if either is out of date
#
# Run it after any change to Cargo.lock and commit the result. The lint job
# runs it with --check. Needs cargo-about 0.9.3 (scripts/install-cargo-about.sh,
# or `cargo install cargo-about --locked --features cli --version 0.9.3`).
set -euo pipefail
cd "$(dirname "$0")/../.."
mode=${1:-}
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo about generate --workspace --all-features --locked --fail \
  -c scripts/notices/about.toml -o "$work/crates" scripts/notices/notices.hbs
{
  cat "$work/crates"
  printf '%s\n' \
    '================================================================================' \
    'MIT License' \
    '' \
    'Used by:' \
    '  leiden-rs 0.8.1, vendored in crates/gnomon/src/leiden (MIT OR Apache-2.0)' \
    ''
  cat crates/gnomon/src/leiden/LICENSE-MIT
} >"$work/notices"

for file in THIRD-PARTY-NOTICES crates/gnomon-python/THIRD-PARTY-NOTICES; do
  if [[ $mode == --check ]]; then
    cmp -s "$work/notices" "$file" ||
      { echo "$file is out of date: run scripts/notices/generate.sh and commit it" >&2; exit 1; }
  else
    cp "$work/notices" "$file"
  fi
done
[[ $mode == --check ]] && echo "THIRD-PARTY-NOTICES is up to date" || echo "wrote THIRD-PARTY-NOTICES"
