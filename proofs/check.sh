#!/usr/bin/env bash
# Translates the functions of `crates/protocol` to Lean, and checks every proof. Needs the shell `nix develop .#proofs`.
set -euo pipefail
cd "$(dirname "$0")"

mkdir -p .lake
rm -rf .lake/src
cp -r ../crates/protocol/src .lake/src
# In Lean, variables and fields with the names `key` and `log` would hide these modules.
sed -i 's/^mod key;/#[path = "key.rs"] mod key_rs;/; s/^pub use key::/pub use key_rs::/
  s/^pub mod log;/#[path = "log.rs"] pub mod log_rs;/' .lake/src/lib.rs

functions=(--start-from crate::switch::next --start-from crate::log_rs::next)
for name in opening open position is_durable current following has_room append stored poll created exists compact compacted; do
  functions+=(--start-from "crate::log_rs::_::$name")
done
for name in state prefixes next; do
  functions+=(--start-from "crate::app::_::$name")
done
charon rustc --preset=aeneas --dest-file .lake/translated.llbc "${functions[@]}" \
  --include 'core::option::{impl core::cmp::PartialEq<_> for core::option::Option<_>}::eq' \
  -- --crate-type lib --crate-name locket_protocol --edition 2024 .lake/src/lib.rs
aeneas -no-progress-bar -backend lean -namespace locket -split-files -subdir Locket/Code -dest . .lake/translated.llbc
[ -n "${TRANSLATE_ONLY:-}" ] || lake build --wfail
