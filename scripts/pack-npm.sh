#!/usr/bin/env bash
# Packs the npm packages as the release publishes them (#69): the main package
# `gnomon-ai`, which names each platform package in optionalDependencies, and
# one `gnomon-ai-<platform>` package per addon found in <addons>.
#
#   scripts/pack-npm.sh <addons> <out>
#
# <addons> holds files named gnomon.<platform>.node, such as
# gnomon.linux-x64-gnu.node (scripts/build-linux.sh and the macOS and Windows
# jobs of .github/workflows/packages.yml make them). The tarballs go to <out>,
# and the script fails if any of them lacks the root LICENSE or
# THIRD-PARTY-NOTICES.
# Needs Node, npm and the napi-rs CLI (`napi`, or set NAPI to another command
# such as "npx --yes -p @napi-rs/cli@3.11.1 napi").
set -euo pipefail
cd "$(dirname "$0")/.."
napi=${NAPI:-napi}
addons=$(cd "${1:?the addons directory}" && pwd)
mkdir -p "${2:?the output directory}"
out=$(cd "$2" && pwd)
crate=crates/gnomon-node
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

pkg="$work/pkg"
mkdir -p "$pkg"
cp "$crate/package.json" "$crate/README.md" "$crate/index.js" "$crate/index.d.ts" "$crate/api.d.ts" "$crate/native.js" "$crate/native.d.ts" \
  "$pkg/"
cp LICENSE THIRD-PARTY-NOTICES "$pkg/"
# One directory per target in package.json, as `napi pre-publish` lays them out.
$napi create-npm-dirs --cwd "$pkg" --npm-dir npm >/dev/null
# npm adds LICENSE to a package by itself but not THIRD-PARTY-NOTICES, so each
# platform package lists it.
node -e '
  const fs = require("fs"), path = require("path")
  const npmDir = process.argv[1]
  for (const dir of fs.readdirSync(npmDir)) {
    const file = path.join(npmDir, dir, "package.json")
    const platform = JSON.parse(fs.readFileSync(file, "utf8"))
    platform.files = [...(platform.files || []), "THIRD-PARTY-NOTICES"]
    fs.writeFileSync(file, JSON.stringify(platform, null, 2))
  }
' "$pkg/npm"
shopt -s nullglob
found=0
# The tarballs this run packs, by the name `npm pack` prints, so that one
# already in <out> is not checked in their place.
packed=()
for addon in "$addons"/gnomon.*.node; do
  platform=$(basename "$addon" .node)
  platform=${platform#gnomon.}
  if [ ! -d "$pkg/npm/$platform" ]; then
    echo "$platform is not a target in $crate/package.json" >&2
    exit 1
  fi
  cp "$addon" "$pkg/npm/$platform/"
  cp LICENSE THIRD-PARTY-NOTICES "$pkg/npm/$platform/"
  packed+=("$(cd "$pkg/npm/$platform" && npm pack --silent --pack-destination "$out")")
  found=$((found + 1))
done
targets=$(find "$pkg/npm" -mindepth 1 -maxdepth 1 -type d | wc -l)
if [ "$found" -ne "$targets" ] && [ -z "${PACK_SOME:-}" ]; then
  echo "found $found addons for $targets targets (set PACK_SOME=1 to pack only these)" >&2
  exit 1
fi

# The main package names every platform package, at its own version.
node -e '
  const fs = require("fs"), path = require("path")
  const [pkgDir, npmDir] = process.argv.slice(1)
  const file = path.join(pkgDir, "package.json")
  const main = JSON.parse(fs.readFileSync(file, "utf8"))
  main.optionalDependencies = {}
  for (const dir of fs.readdirSync(npmDir).sort()) {
    const platform = JSON.parse(fs.readFileSync(path.join(npmDir, dir, "package.json"), "utf8"))
    main.optionalDependencies[platform.name] = platform.version
  }
  fs.writeFileSync(file, JSON.stringify(main, null, 2))
' "$pkg" "$pkg/npm"
packed+=("$(cd "$pkg" && npm pack --silent --pack-destination "$out")")

# Every artifact carries the root LICENSE and THIRD-PARTY-NOTICES
# (docs/releasing.md).
for tarball in "${packed[@]}"; do
  for file in LICENSE THIRD-PARTY-NOTICES; do
    tar -xzOf "$out/$tarball" "package/$file" 2>/dev/null | cmp -s - "$file" ||
      { echo "$tarball does not hold the root $file, or cannot be read" >&2; exit 1; }
  done
done
ls "$out"
