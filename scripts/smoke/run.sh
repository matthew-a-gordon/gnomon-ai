#!/usr/bin/env bash
# Installs the built artifacts on this machine, as a user would, and smoke
# tests each (#69). CI runs it on each target: inside Amazon Linux 2023 for
# the glibc Linux artifacts, inside Alpine for the musl ones, and on the macOS
# and Windows runners.
#
#   scripts/smoke/run.sh <dist> <version> [<database url>]
#
# <dist> holds wheels/*.whl, npm/*.tgz and, on Linux, server/gnomon-*. The
# wheel comes from <dist>/wheels only (pip picks the one whose tags fit this
# platform), and the npm packages install from their tarballs with no network
# and no build step. Without a database each artifact is loaded and its
# version checked; with one, each calls run_queue. The wheel must hold the
# root LICENSE and THIRD-PARTY-NOTICES.
#
#   SMOKE_PYTHON   the interpreter to install the wheel into (default python3)
#   SMOKE_PARTS    which artifacts to test (default "python node server")
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dist=$(cd "${1:?the dist directory}" && pwd)
version=${2:?the expected version}
database_url=${3:-}
python=${SMOKE_PYTHON:-python3}
parts=${SMOKE_PARTS:-python node server}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

for part in $parts; do
  echo "== $part"
  case "$part" in
    python)
      "$python" -m venv "$work/venv"
      venv_python="$work/venv/bin/python"
      [ -x "$venv_python" ] || venv_python="$work/venv/Scripts/python.exe"
      "$venv_python" -m pip install --quiet --no-index --find-links "$dist/wheels" "gnomon-ai==$version"
      # Every artifact carries the root LICENSE and THIRD-PARTY-NOTICES
      # (docs/releasing.md).
      "$venv_python" - "$here/../.." <<'PY'
import importlib.metadata, pathlib, sys
files = importlib.metadata.distribution("gnomon-ai").files or []
for name in ("LICENSE", "THIRD-PARTY-NOTICES"):
    found = [f for f in files if f.name == name and ".dist-info" in str(f)]
    expected = (pathlib.Path(sys.argv[1]) / name).read_text()
    if not found or pathlib.Path(found[0].locate()).read_text() != expected:
        sys.exit(f"the wheel does not hold the root {name}")
print("the wheel holds LICENSE and THIRD-PARTY-NOTICES")
PY
      # Run from the work directory, so `import gnomon` finds the wheel.
      (cd "$work" && "$venv_python" "$here/smoke.py" "$version" ${database_url:+"$database_url"})
      ;;
    node)
      # This platform's package, in napi-rs's naming.
      # shellcheck disable=SC2016 # the JS template literal is not shell
      platform=$(node -e '
        const { platform, arch } = process
        const libc = platform !== "linux" ? "" :
          process.report.getReport().header.glibcVersionRuntime ? "-gnu" : "-musl"
        console.log(`${platform}-${arch}${platform === "win32" ? "-msvc" : libc}`)')
      mkdir -p "$work/app"
      (cd "$work/app" && npm init -y >/dev/null &&
        npm install --offline --no-audit --no-fund --ignore-scripts \
          "$dist/npm/gnomon-ai-$version.tgz" "$dist/npm/gnomon-ai-$platform-$version.tgz" >/dev/null)
      cp "$here/smoke.js" "$work/app/"
      (cd "$work/app" && node smoke.js "$version" ${database_url:+"$database_url"})
      ;;
    server)
      # A downloaded artifact loses its mode, and <dist> may be read-only.
      binary="$work/gnomon"
      cp "$dist/server/gnomon-$version-$(uname -m)-unknown-linux-musl" "$binary"
      chmod +x "$binary"
      "$here/server.sh" "$binary" "$version" ${database_url:+"$database_url"}
      ;;
    *) echo "unknown part: $part" >&2; exit 2 ;;
  esac
done
echo "smoke tests passed"
