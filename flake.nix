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
          platform: f nixpkgs.legacyPackages.${platform} (workspace nixpkgs.legacyPackages.${platform})
        );

      # The Cargo workspace on the toolchain of rust-toolchain.toml.
      workspace =
        pkgs:
        let
          rust = pkgs: (rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (crane.mkLib pkgs).overrideToolchain rust;
          common = {
            pname = "locket";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                (craneLib.fileset.commonCargoSources ./.)
                # The WIT packages, and the links of the apps to them.
                (lib.fileset.fileFilter (file: file.hasExt "wit" || file.type == "symlink") ./.)
              ];
            };
            # The tests of the runtime build its apps and those of the example.
            cargoVendorDir = craneLib.vendorMultipleCargoDeps {
              cargoLockList = [
                ./Cargo.lock
                ./crates/runtime/tests/apps/Cargo.lock
                ./example/alerts/Cargo.lock
                ./example/comments/Cargo.lock
              ];
            };
            strictDeps = true;
          };
          args = common // {
            cargoArtifacts = craneLib.buildDepsOnly common;
          };
        in
        {
          toolchain = rust pkgs;
          package = craneLib.buildPackage (args // { doCheck = false; });
          checks = {
            clippy = craneLib.cargoClippy (
              args // { cargoClippyExtraArgs = "--workspace --all-targets -- --deny warnings"; }
            );
            doc = craneLib.cargoDoc (args // { env.RUSTDOCFLAGS = "--deny warnings"; });
            fmt = craneLib.cargoFmt { inherit (common) pname src; };
            test = craneLib.cargoTest args;
          };
        };
    in
    {
      lib.mkFlake = import ./nix/configuration.nix inputs;
      packages = each (_: workspace: { default = workspace.package; });
      checks = each (
        pkgs: workspace:
        workspace.checks
        // {
          configuration = import ./nix/tests/configuration.nix { inherit self pkgs; };
        }
      );
      devShells = each (
        pkgs: workspace: {
          default = pkgs.mkShell { packages = [ workspace.toolchain ]; };
        }
      );
      formatter = each (pkgs: _: pkgs.nixfmt-tree);
    };
}
