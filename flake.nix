# The aggregator: every crate's nix/ contributes its own module, and this
# file only names them.
{
  description = "belmont: declared clusters, a mesh, one log";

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

    # A pass-through: build's pool expression consumes it, reached through
    # this flake's own inputs at composition.
    impermanence.url = "github:nix-community/impermanence";

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { ... }:
      let
        toolchainModule = import ./toolchain.nix {
          inherit (inputs) rust-overlay crane treefmt-nix;
        };
      in
      {
        systems = [
          "aarch64-linux"
          "x86_64-linux"
          "aarch64-darwin"
        ];

        imports = [
          toolchainModule
          ./bin/host/nixos/nix/flake-module.nix
          ./crates/build/nix/flake-module.nix
          ./crates/log/nix/flake-module.nix
          ./bin/services/builder/nix/flake-module.nix
        ];

        # The operator's declared linux builder (bin/services/builder/nix/darwin.nix),
        # imported by the operator's own nix-darwin flake. Activation is that
        # flake's deliberate step, documented in the module's header.
        flake.darwinModules.builder = ./bin/services/builder/nix/darwin.nix;
      }
    );
}
