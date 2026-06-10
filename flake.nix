# palm — the tool. Reads a cluster-data repo (the `data` input; the CLI
# wires it on every invocation) and produces machines from it. This flake is
# also the template shape for every 012 application: flake-parts + crane +
# rust-toolchain.toml, with nextest/clippy/fmt as the check set.
{
  description = "palm — reads cluster data, produces machines (012 host plane)";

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

    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # The cluster-data repo this palm builds from; the CLI wires the real
    # location on every invocation.
    data = {
      url = "git+file:///home/dyl/infra";
      flake = false;
    };
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { withSystem, ... }:
      {
        systems = [
          "aarch64-linux"
          "x86_64-linux"
          "aarch64-darwin"
        ];

        imports = [ inputs.treefmt-nix.flakeModule ];

        flake.nixosConfigurations =
          (import ./nix/world.nix {
            lib = inputs.nixpkgs.lib;
            nixpkgs = inputs.nixpkgs;
            disko = inputs.disko;
            root = inputs.data.outPath;
            palmFor =
              system:
              withSystem system (
                { config, ... }:
                {
                  hostd = config.packages.hostd;
                  component = config.packages.palm-component;
                }
              );
          }).nixosConfigurations;

        perSystem =
          { system, config, ... }:
          let
            pkgs = import inputs.nixpkgs {
              inherit system;
              overlays = [ inputs.rust-overlay.overlays.default ];
            };

            toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
            craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

            # One arg set feeds the dep cache, the package, and the checks, so
            # adding build inputs can never desync them. The source filter
            # keeps .wit files alongside the cargo sources (wit-bindgen reads
            # them at compile time).
            # keeps .wit files and the scaffold templates alongside cargo sources
            srcFilter =
              path: type:
              (builtins.match ".*\\.wit$" path != null)
              || (builtins.match ".*/templates/.*" path != null)
              || (craneLib.filterCargoSources path type);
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
            packages = {
              default = craneLib.buildPackage (
                args
                // {
                  pname = "palm";
                  cargoExtraArgs = "-p palm";
                }
              );

              # The host daemon: the native layer every member runs.
              hostd = craneLib.buildPackage (
                args
                // {
                  pname = "hostd";
                  cargoExtraArgs = "-p hostd";
                }
              );

              # palm-core compiled as a wasm component: the same pure core the
              # CLI links natively, exported through the palm:host control
              # world for hostd to run.
              palm-component = craneLib.buildPackage (
                commonArgs
                // {
                  pname = "palm-component";
                  cargoExtraArgs = "-p palm-core";
                  CARGO_BUILD_TARGET = "wasm32-wasip2";
                  doCheck = false;
                  installPhaseCommand = ''
                    mkdir -p $out/lib
                    cp target/wasm32-wasip2/release/palm_core.wasm $out/lib/palm.wasm
                  '';
                }
              );
            };

            devShells.default = pkgs.mkShell {
              packages = [
                toolchain
                pkgs.cargo-nextest
                pkgs.nixos-anywhere
                pkgs.nixos-facter
              ];
            };

            checks = {
              # The loopback test consumes the built component instead of
              # invoking cargo inside the sandbox.
              nextest = craneLib.cargoNextest (
                args
                // {
                  cargoNextestExtraArgs = "--no-tests=pass";
                  PALM_COMPONENT = "${config.packages.palm-component}/lib/palm.wasm";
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
      }
    );
}
