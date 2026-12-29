#!/usr/bin/env bash
# Translates the functions of `crates/protocol` to Lean, and checks every proof. Needs the shell `nix develop .#proofs`.
set -euo pipefail
cd "$(dirname "$0")"

mkdir -p .lake
charon rustc --preset=aeneas --dest-file .lake/translated.llbc \
  --start-from crate::switch::next \
  --include 'core::option::{impl core::cmp::PartialEq<_> for core::option::Option<_>}::eq' \
  -- --crate-type lib --crate-name locket_protocol --edition 2024 ../crates/protocol/src/lib.rs
aeneas -no-progress-bar -warnings-as-errors -backend lean -namespace locket -dest Locket/Code .lake/translated.llbc
lake build --wfail
