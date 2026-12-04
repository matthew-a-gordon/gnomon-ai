#!/usr/bin/env bash
# Builds a Linux release artifact inside a container, for the machine's own
# architecture (x86_64 or aarch64), and puts it in dist/. CI runs it on an
# x64 and an arm64 runner (.github/workflows/packages.yml); it runs the same
# on a developer machine with Docker.
#
#   scripts/build-linux.sh server        static musl `gnomon` binary
#   scripts/build-linux.sh node gnu      Node addon for glibc 2.28 and up
#   scripts/build-linux.sh node musl     Node addon for musl (Alpine)
#
# The wheels are built by maturin's own containers, not here.
#
# The server binary links musl statically (Rust's musl target does so by
# default), so it runs on any Linux of its architecture, and the container
# image needs no libc. A musl cdylib cannot link the C runtime statically, so
# the musl addon turns crt-static off, as napi-rs does. The glibc addon is
# built in the manylinux_2_28 image, so it loads on glibc 2.28 and newer,
# which takes in Amazon Linux 2023 (2.34) and Debian 10 and up.
set -euo pipefail
cd "$(dirname "$0")/.."

what=${1:?say server or node}
libc=${2:-musl}
toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
machine=$(uname -m)
case "$machine" in
  x86_64 | amd64) arch=x86_64 node_arch=x64 ;;
  aarch64 | arm64) arch=aarch64 node_arch=arm64 ;;
  *) echo "no Linux build for $machine" >&2; exit 1 ;;
esac

# Each image builds into its own target directory, so a host build and the
# container's never mix.
alpine="rust:${toolchain}-alpine3.22"
manylinux="quay.io/pypa/manylinux_2_28_${arch}"

case "$what/$libc" in
  server/musl)
    image=$alpine
    # OTLP export is compiled in and stays off unless server.otlp is set (#67).
    build="apk add --no-cache build-base cmake perl >/dev/null &&
      cargo build --release --locked -p gnomon-server --features otlp --target-dir target/alpine &&
      cp target/alpine/release/gnomon dist/gnomon-${version}-${arch}-unknown-linux-musl"
    ;;
  node/musl)
    image=$alpine
    build="apk add --no-cache build-base cmake perl >/dev/null &&
      RUSTFLAGS='-C target-feature=-crt-static' \
        cargo build --release --locked -p gnomon-node --target-dir target/alpine-cdylib &&
      cp target/alpine-cdylib/release/libgnomon_node.so dist/gnomon.linux-${node_arch}-musl.node"
    ;;
  node/gnu)
    image=$manylinux
    build="curl -sSf https://sh.rustup.rs | sh -s -- -y --quiet --profile minimal --default-toolchain none &&
      . \$HOME/.cargo/env &&
      cargo build --release --locked -p gnomon-node --target-dir target/manylinux_2_28 &&
      cp target/manylinux_2_28/release/libgnomon_node.so dist/gnomon.linux-${node_arch}-gnu.node"
    ;;
  *) echo "unknown artifact: $what $libc" >&2; exit 1 ;;
esac

mkdir -p dist
docker run --rm \
  -v "$PWD:/src" -w /src \
  -v gnomon-cargo-registry:/usr/local/cargo/registry \
  -e CARGO_PROFILE_RELEASE_DEBUG=0 -e CARGO_PROFILE_RELEASE_STRIP=symbols \
  "$image" sh -euc "$build && chown -R $(id -u):$(id -g) dist target"
ls -l dist
