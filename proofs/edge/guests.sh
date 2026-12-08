#!/usr/bin/env bash
# Builds the guests for wasm32-wasip3, release, into target/wasm32-wasip3/release. ring's C is
# compiled by an unwrapped clang of rustc's LLVM (23), whose objects link with WASI 0.3's
# cooperative threading; llvm-ar archives them.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
clang=$(nix build nixpkgs#llvmPackages_23.clang-unwrapped --no-link --print-out-paths)
llvm=$(nix build nixpkgs#llvmPackages_23.llvm --no-link --print-out-paths)
export CC_wasm32_wasip3="$clang/bin/clang" AR_wasm32_wasip3="$llvm/bin/llvm-ar"
# 128-bit SIMD, which wasmtime compiles to the host's vector instructions: blake3 uses it.
export CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS="-C target-feature=+simd128"
exec "$here/../../nix/cg" build --manifest-path "$here/Cargo.toml" --target wasm32-wasip3 --release \
  -p guest-gateway -p guest-service -p guest-blobs -p guest-handshake "$@"
