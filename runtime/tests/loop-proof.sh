#!/usr/bin/env bash
# Commit 3's loop proof: build iggy-server and the template component through nix, then drive runtimed's
# consume loop against a scratch broker (runtime/tests/loop.rs, the ignored `loop_proof`). Real broker,
# real wasmtime, real event-log — the wiring the workspace gate cannot exercise in its sandbox.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

IGGY_SERVER="$(nix build --no-link --print-out-paths "$root#iggy-server")/bin/iggy-server"
component="$(nix build --no-link --print-out-paths "path:$root/template/app#component" --override-input belmont "path:$root")"
export IGGY_SERVER
export RUNTIME_TEST_COMPONENT="$component/lib/app-template.wasm"

nix shell nixpkgs#gcc --command \
  cargo test -p runtime --test loop -- --ignored --nocapture loop_proof
