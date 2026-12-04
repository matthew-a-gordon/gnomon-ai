#!/usr/bin/env bash
# Builds the Node binding for this platform, packs it as npm publishes it (the
# main package and this platform's package), installs both tarballs into a
# throwaway directory with no network and no build step, and runs the Node
# tests against the test database: the conformance cases through the
# installed package, and the binding's own `node --test` suite.
#
#   scripts/test-node.sh [types | extra cargo nextest arguments]
#
# Needs Node, npm, the napi-rs CLI (`napi`, or set NAPI to another command
# such as "npx --yes -p @napi-rs/cli@3.11.1 napi") and Docker. Set
# GNOMON_TEST_CONTAINER_PREFIX to name the container, as scripts/test.sh
# does. It also fails when a checked-in type file differs from what
# generates it (ADR-0016): native.js and native.d.ts from napi-rs, and
# api.d.ts from the server's OpenAPI document (scripts/api-types.js). Then
# `tsc --noEmit` compiles the type files and tests/types.ts, with the
# TypeScript that crates/gnomon-node/package-lock.json pins.
#
# `types` stops after those checks, so it needs no Docker.
set -euo pipefail
cd "$(dirname "$0")/.."
napi=${NAPI:-napi}
crate=crates/gnomon-node
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mode=${1:-}
[[ $mode == types ]] && shift

# The request and response types come from the OpenAPI document, which
# gnomon-server checks against the Rust types.
node "$crate/scripts/api-types.js" crates/gnomon-server/openapi.json "$work/api.d.ts"
if ! diff -u "$crate/api.d.ts" "$work/api.d.ts"; then
  echo "$crate/api.d.ts is out of date: run 'npm run types' in $crate and commit it" >&2
  exit 1
fi

pkg="$work/pkg"
mkdir -p "$pkg" "$work/tgz" "$work/app"
cp "$crate/package.json" "$crate/README.md" "$crate/index.js" "$crate/index.d.ts" "$crate/api.d.ts" "$pkg/"
$napi build --platform --release \
  --manifest-path "$crate/Cargo.toml" \
  --package-json-path "$pkg/package.json" \
  --output-dir "$pkg" --js native.js --dts native.d.ts
for generated in native.js native.d.ts; do
  if ! diff -u "$crate/$generated" "$pkg/$generated"; then
    echo "$crate/$generated is out of date: run 'npm run build' in $crate and commit it" >&2
    exit 1
  fi
done

# The type files compile under strict TypeScript, and tests/types.ts checks
# what they allow and refuse. TypeScript is the package's one dev
# dependency, installed from the lockfile at the version it pins.
(cd "$crate" && npm ci --ignore-scripts --no-audit --no-fund >/dev/null)
(cd "$crate" && ./node_modules/.bin/tsc -p tsconfig.json)

[[ $mode == types ]] && exit 0

# One package per platform, as `napi pre-publish` lays them out, with the
# main package naming each in optionalDependencies.
$napi create-npm-dirs --cwd "$pkg" --npm-dir npm
platform="$(basename "$pkg"/gnomon.*.node .node)"
platform="${platform#gnomon.}"
# `napi artifacts` wants every target's file; this build made one.
cp "$pkg/gnomon.$platform.node" "$pkg/npm/$platform/"
node -e '
  const fs = require("fs"), path = require("path")
  const [pkgDir, npmDir] = process.argv.slice(1)
  const file = path.join(pkgDir, "package.json")
  const main = JSON.parse(fs.readFileSync(file, "utf8"))
  main.optionalDependencies = {}
  for (const dir of fs.readdirSync(npmDir)) {
    const platform = JSON.parse(fs.readFileSync(path.join(npmDir, dir, "package.json"), "utf8"))
    main.optionalDependencies[platform.name] = platform.version
  }
  fs.writeFileSync(file, JSON.stringify(main, null, 2))
' "$pkg" "$pkg/npm"
(cd "$pkg" && npm pack --silent --pack-destination "$work/tgz" >/dev/null)
(cd "$pkg/npm/$platform" && npm pack --silent --pack-destination "$work/tgz" >/dev/null)

# The install: no network, no compiler, no Rust.
(cd "$work/app" && npm init -y >/dev/null &&
  npm install --offline --no-audit --no-fund --ignore-scripts "$work"/tgz/*.tgz >/dev/null)
test -f "$work/app/node_modules/gnomon-ai-$platform/gnomon.$platform.node"

GNOMON_TEST_NODE_MODULES="$work/app/node_modules" \
  cargo nextest run -p gnomon --test conformance_node --run-ignored only "$@"
