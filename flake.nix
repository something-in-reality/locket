{
  description = "Manages NixOS and nix-darwin hosts and their external resources from one configuration";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    hjem = {
      url = "github:feel-co/hjem";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Builds the launcher of a Mac. Another revision is another program for macOS, to which it has not given Full Disk
    # Access.
    launcher-nixpkgs.url = "github:nixos/nixpkgs/f9a75f41be3a74eab55d3a7679d34ad6cc0da977";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{
      self,
      nixpkgs,
      crane,
      rust-overlay,
      ...
    }:
    let
      inherit (nixpkgs) lib;
      each =
        f:
        lib.genAttrs [ "aarch64-linux" "x86_64-linux" "aarch64-darwin" ] (
          platform: f nixpkgs.legacyPackages.${platform}
        );

      # crane with the toolchain of rust-toolchain.toml.
      craneFor =
        pkgs:
        (crane.mkLib pkgs).overrideToolchain (
          pkgs: (rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml
        );

      # The Cargo workspace.
      workspace =
        pkgs:
        let
          craneLib = craneFor pkgs;
          common = {
            pname = "locket";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                (craneLib.fileset.commonCargoSources ./.)
                # The WIT packages, and the links of the apps to them.
                (lib.fileset.fileFilter (file: file.hasExt "wit" || file.type == "symlink") ./.)
                # The texts of `locket`.
                ./crates/locket/src
                ./example/connections/flake.nix
                ./example/users/alice/default.nix
              ];
            };
            # The tests of the runtime build its apps and those of the example.
            cargoVendorDir = craneLib.vendorMultipleCargoDeps {
              # With their hashes, the evaluation does not fetch the Git dependencies, and the store can have them already.
              outputHashes = {
                "git+https://github.com/nix-community/harmonia?rev=e39f0d0fb469abbf3f45ff867e62dd283d1ba8aa#e39f0d0fb469abbf3f45ff867e62dd283d1ba8aa" =
                  "sha256-VDbvPVVifzPe3ol1knzSQllu6msWIKcNyhM2DHAz+xk=";
                "git+https://github.com/something-in-reality/nyx?rev=9fa6b04b400bf2043f845fccf7b6ef26303ba684#9fa6b04b400bf2043f845fccf7b6ef26303ba684" =
                  "sha256-tVL0YCh6a2chFkBlmez+w7sZsS47PpYt57eIX/HlTno=";
              };
              cargoLockList = [
                ./Cargo.lock
                ./crates/runtime/tests/apps/Cargo.lock
                ./example/alerts/Cargo.lock
                ./example/clock/Cargo.lock
                ./example/comments/Cargo.lock
                ./example/connections/Cargo.lock
                ./example/forecast/Cargo.lock
                ./example/simulation/Cargo.lock
              ];
            };
            strictDeps = true;
          };
          args = common // {
            cargoArtifacts = craneLib.buildDepsOnly common;
          };
        in
        {
          package = craneLib.buildPackage (args // { doCheck = false; });
          # The app that decides the steps of the hosts, and the providers.
          components = lib.genAttrs [ "switch" "cloudflare" "github" "google-cloud" ] (
            name:
            craneLib.buildPackage (
              common
              // {
                pname = "locket-${name}";
                cargoExtraArgs = "--locked --package locket-${name}";
                env.CARGO_BUILD_TARGET = "wasm32-wasip3";
                doCheck = false;
                installPhaseCommand = "cp target/wasm32-wasip3/release/${
                  lib.replaceStrings [ "-" ] [ "_" ] "locket-${name}"
                }.wasm $out";
              }
            )
          );
          checks = {
            clippy = craneLib.cargoClippy (
              args // { cargoClippyExtraArgs = "--workspace --all-targets -- --deny warnings"; }
            );
            doc = craneLib.cargoDoc (args // { env.RUSTDOCFLAGS = "--deny warnings"; });
            fmt = craneLib.cargoFmt { inherit (common) pname src; };
            test = craneLib.cargoTest (
              args
              // {
                # iroh determines the addresses of a host only if it has an interface other than the loopback, which a
                # build does not. `.githooks/pre-push` runs this test.
                cargoTestExtraArgs = "--no-fail-fast -- --skip a_public_host_publishes_its_addresses";
                nativeBuildInputs = [
                  pkgs.git
                  pkgs.lsof
                  pkgs.pebble
                ];
                LOG_RUNS = 500;
                # An HTTP client loads the certificates of the system, which a build does not have.
                SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
                SEEDS = 100;
              }
            );
          };
        };

      # The tests with machines. `pkgs.testers` runs them.
      machines =
        pkgs:
        import ./nix/tests/locket.nix { inherit self pkgs; }
        // lib.genAttrs [ "deploy" "google-cloud" "restore" "state" ] (
          name: import ./nix/tests/${name}.nix { inherit self pkgs; }
        );
    in
    {
      lib = {
        mkFlake = import ./nix/configuration.nix inputs;
        mkApp = import ./nix/app.nix { inherit each craneFor; };
      };
      nixosModules.disk = ./nix/disk.nix;
      packages = each (
        pkgs:
        {
          default = (workspace pkgs).package;
        }
        // (workspace pkgs).components
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          image = (import ./nix/image.nix { inherit self pkgs; }).config.system.build.image;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin (import ./nix/mac.nix { inherit self pkgs; })
      );
      checks = each (
        pkgs:
        (workspace pkgs).checks
        // {
          configuration = import ./nix/tests/configuration.nix { inherit self pkgs; };
          sources = import ./nix/tests/sources.nix { inherit self pkgs; };
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          machines pkgs // { browser = import ./nix/tests/browser.nix { inherit self pkgs; }; }
        )
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin (
          let
            linux = nixpkgs.legacyPackages.aarch64-linux // {
              # The machines have an image of the store in place of a shared directory, in which the names that differ only
              # by case are those that Nix gives them on macOS.
              testers.runNixOSTest =
                test:
                pkgs.testers.runNixOSTest {
                  imports = [ test ];
                  defaults =
                    { config, ... }:
                    {
                      virtualisation = lib.genAttrs [ "useNixStoreImage" "writableStore" ] (
                        _: lib.mkDefault config.virtualisation.directBoot.enable
                      );
                    };
                };
            };
          in
          machines linux
          // {
            guests = import ./nix/tests/guests.nix {
              inherit self;
              pkgs = linux;
            };
          }
        )
        // lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == "aarch64-linux") {
          proofs = (import ./proofs { inherit pkgs rust-overlay; }).check;
        }
      );
      devShells = each (
        pkgs:
        {
          default = (craneFor pkgs).devShell {
            packages = [
              pkgs.cargo-nextest
              # The tests of `locket-web` order certificates from it.
              pkgs.pebble
              # They ask it for the port of Pebble.
              pkgs.lsof
            ];
            # The checks before a push.
            shellHook = "git config core.hooksPath .githooks";
          };
        }
        // lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == "aarch64-linux") {
          proofs = (import ./proofs { inherit pkgs rust-overlay; }).shell;
        }
      );
      formatter = each (pkgs: pkgs.nixfmt-tree);
    };
}
