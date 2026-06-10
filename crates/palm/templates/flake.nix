# __NAME__ — a 012 application: a wasm component built by the standard
# template (flake-parts + crane + rust-toolchain.toml).
{
  description = "__NAME__ — a 012 application";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    crane.url = "github:ipetkov/crane";

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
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

      imports = [ inputs.treefmt-nix.flakeModule ];

      perSystem =
        { system, ... }:
        let
          pkgs = import inputs.nixpkgs {
            inherit system;
            overlays = [ inputs.rust-overlay.overlays.default ];
          };

          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

          # One arg set feeds the dep cache, the package, and the checks; the
          # filter keeps .wit files alongside the cargo sources.
          srcFilter =
            path: type: (builtins.match ".*\\.wit$" path != null) || (craneLib.filterCargoSources path type);
          commonArgs = {
            src = inputs.nixpkgs.lib.cleanSourceWith {
              src = craneLib.path ./.;
              filter = srcFilter;
            };
            strictDeps = true;
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
          args = commonArgs // {
            inherit cargoArtifacts;
          };
        in
        {
          # The component — what hosts run.
          packages.default = craneLib.buildPackage (
            commonArgs
            // {
              pname = "__NAME__";
              CARGO_BUILD_TARGET = "wasm32-wasip2";
              doCheck = false;
              installPhaseCommand = ''
                mkdir -p $out/lib
                cp target/wasm32-wasip2/release/__UNDERSCORE_NAME__.wasm $out/lib/__NAME__.wasm
              '';
            }
          );

          devShells.default = pkgs.mkShell {
            packages = [
              toolchain
              pkgs.cargo-nextest
            ];
          };

          checks = {
            # test — `--no-tests=pass` until the first `#[test]` lands.
            nextest = craneLib.cargoNextest (
              args
              // {
                cargoNextestExtraArgs = "--no-tests=pass";
              }
            );

            clippy = craneLib.cargoClippy (
              args
              // {
                cargoClippyExtraArgs = "--all-targets -- --deny warnings";
              }
            );
          };

          treefmt = {
            projectRootFile = "flake.nix";
            programs.nixfmt.enable = true;
            programs.rustfmt.enable = true;
            programs.taplo.enable = true;
          };
        };
    };
}
