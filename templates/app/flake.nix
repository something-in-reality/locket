{
  description = "app-template, a locket app: a WebAssembly component";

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
          config,
          lib,
          pkgs,
          ...
        }:
        let
          toolchain =
            pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              (craneLib.fileset.commonCargoSources ./.)
              ./src/index.html
            ];
          };
          common = {
            inherit src;
            strictDeps = true;
          };
          wasm = common // {
            CARGO_BUILD_TARGET = "wasm32-wasip3";
          };
        in
        {
          # The component a locket's builder builds and its hosts run: `$out/component.wasm`.
          packages.default = craneLib.buildPackage (
            wasm
            // {
              cargoArtifacts = craneLib.buildDepsOnly wasm;
              doCheck = false;
              installPhaseCommand = ''
                install -D target/wasm32-wasip3/release/component.wasm $out/component.wasm
              '';
            }
          );
          # The tests, on this system, loading the package's component.
          checks.default = craneLib.cargoTest (
            common
            // {
              cargoArtifacts = craneLib.buildDepsOnly common;
              COMPONENT = "${config.packages.default}/component.wasm";
            }
          );
          devShells.default = craneLib.devShell { };
        };
    };
}
