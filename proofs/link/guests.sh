#!/usr/bin/env bash
# Builds the guests for wasm32-wasip3, release, into target/wasm32-wasip3/release.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
exec "$here/../../nix/cg" build --manifest-path "$here/Cargo.toml" --target wasm32-wasip3 --release \
  -p guest-site -p guest-prover "$@"
