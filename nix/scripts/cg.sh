#!/usr/bin/env bash
# `cg` and `nix/cg`: runs cargo with the given arguments in the dev shell of the worktree it is called from: one run
# at a time on this machine, and a build directory per worktree.
set -euo pipefail
top=$(git rev-parse --show-toplevel)
builds="$HOME/.cargo/build"
mkdir -p "$builds"
exec flock "$builds/cargo.lock" direnv exec "$top" \
  cargo --config "build.build-dir='$builds/locket-$(basename "$top")'" "$@"
