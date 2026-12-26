{
  description = "Manages NixOS and nix-darwin hosts and their external resources from one configuration";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rust-overlay,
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
                ./wit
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
      packages = each (_: workspace: { default = workspace.package; });
      checks = each (_: workspace: workspace.checks);
      devShells = each (
        pkgs: workspace: {
          default = pkgs.mkShell { packages = [ workspace.toolchain ]; };
        }
      );
      formatter = each (pkgs: _: pkgs.nixfmt-tree);
    };
}
