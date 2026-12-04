{
  description = "app-template: a WebAssembly component of WASI worlds";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      perSystem =
        {
          lib,
          pkgs,
          ...
        }:
        let
          toolchain =
            pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
          args = {
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                (craneLib.fileset.commonCargoSources ./.)
                ./src
                ./wit
              ];
            };
            strictDeps = true;
            CARGO_BUILD_TARGET = "wasm32-wasip3";
          };
        in
        {
          # The component, `$out/component.wasm`, once the logic's tests pass on this system's own
          # target.
          packages.default = craneLib.buildPackage (
            args
            // {
              cargoArtifacts = craneLib.buildDepsOnly args;
              checkPhaseCargoCommand = "cargoWithProfile test --locked --target ${pkgs.stdenv.hostPlatform.rust.rustcTarget}";
              installPhaseCommand = ''
                install -D target/wasm32-wasip3/release/component.wasm $out/component.wasm
              '';
            }
          );
          devShells.default = craneLib.devShell { };
        };
    };
}
