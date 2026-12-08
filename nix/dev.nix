# The dev shell and the formatter.
{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    { pkgs, ... }:
    let
      # The toolchain rust-toolchain.toml names, with the target every component builds for.
      toolchain =
        (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile
          ../rust-toolchain.toml;
      # The LLVM of rustc: its unwrapped clang compiles ring's C for wasm32-wasip3, whose objects
      # link with WASI 0.3's cooperative threading, and its llvm-ar archives them.
      llvm = pkgs.llvmPackages_23;
    in
    {
      devShells.default = pkgs.mkShell {
        packages = [
          toolchain
          pkgs.cargo-nextest
          pkgs.wasm-tools
        ];
        env = {
          CC_wasm32_wasip3 = "${llvm.clang-unwrapped}/bin/clang";
          AR_wasm32_wasip3 = "${llvm.llvm}/bin/llvm-ar";
          # 128-bit SIMD, which wasmtime compiles to the host's vector instructions.
          CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = "-C target-feature=+simd128";
        };
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = toolchain;
        };
      };
    };
}
