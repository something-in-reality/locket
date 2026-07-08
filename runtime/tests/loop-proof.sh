#!/usr/bin/env bash
# The loop proof: build iggy-server and the template component through nix, then drive the
# production consume loop against a scratch broker and an ephemeral postgres
# (runtime/tests/loop.rs, the ignored `loop_proof`). The wiring the workspace gate cannot
# exercise in its sandbox.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

IGGY_SERVER="$(nix build --no-link --print-out-paths "$root#iggy-server")/bin/iggy-server"
component="$(nix build --no-link --print-out-paths "path:$root/template/app#component" --override-input belmont "path:$root")"
export IGGY_SERVER
export RUNTIME_TEST_COMPONENT="$component/lib/app-template.wasm"

nix shell nixpkgs#gcc nixpkgs#postgresql --command \
  cargo test -p runtime --test loop -- --ignored --nocapture loop_proof
