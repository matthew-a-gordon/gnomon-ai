#!/usr/bin/env bash
# Gets the test database image before the tests run, so no test pulls it inside
# its time limit. Used by both test jobs of .github/workflows/ci.yml.
#
# A registry that refuses a pull ("Rate exceeded", "Data limit exceeded") is
# tried PULL_ATTEMPTS times, PULL_DELAY_SECONDS apart. If every attempt fails
# and TEST_IMAGE_MIRROR_REF is set, the same image is pulled from that second
# registry, by digest, and tagged with TEST_IMAGE_REF, the name the harness in
# crates/gnomon/tests/support/server.rs requests. Every registry error is
# printed, and the script fails when nothing could be pulled.
#
#   TEST_IMAGE_REF          the pinned image the harness requests (required)
#   TEST_IMAGE_MIRROR_REF   the same image on a second registry, by digest
#   PULL_ATTEMPTS           tries per registry (default 4)
#   PULL_DELAY_SECONDS      seconds between tries (default 20)
set -uo pipefail

ref=${TEST_IMAGE_REF:?TEST_IMAGE_REF names the image the harness requests}
mirror=${TEST_IMAGE_MIRROR_REF:-}
attempts=${PULL_ATTEMPTS:-4}
delay=${PULL_DELAY_SECONDS:-20}

pull() {
  local image=$1 n
  for ((n = 1; n <= attempts; n++)); do
    if docker pull "$image"; then
      return 0
    fi
    echo "pull of $image failed (attempt $n of $attempts)" >&2
    if ((n < attempts)); then sleep "$delay"; fi
  done
  return 1
}

if pull "$ref"; then
  exit 0
fi

if [ -n "$mirror" ]; then
  echo "Pulling $mirror instead, to tag it $ref" >&2
  if pull "$mirror"; then
    docker tag "$mirror" "$ref"
    exit 0
  fi
fi

echo "::error::No registry gave the test database image $ref" >&2
exit 1
