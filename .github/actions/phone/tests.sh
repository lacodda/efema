#!/usr/bin/env bash
# The client's tests on a phone's system: the wire, the seal, the client
# with a relay beside it, and connections torn between them. The same list
# for Android and iOS.
#
#   tests.sh <rust target> [cargo test's options]
#
# What is left out is not about the device: the tests that read the
# repository's own pages, and the buckets and shares of other jobs.
set -euo pipefail

target="$1"
shift
cargo test --target "$target" -p efema-proto -p lacodda-seal -p efema \
  --lib --test access --test client --test copy --test torn "$@"
