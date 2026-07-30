# belmont: the deploy plane — palm and composeLock. Coupled to no cluster
# repo: the CLI applies composeLock to a fresh lock each invocation.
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
        toolchainModule = import ./nix/build/toolchain.nix {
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
          ./nix/lib.nix
          ./palm/nix/flake-module.nix
          ./belmont-nixos/nix/flake-module.nix
          ./services/log/nix/flake-module.nix
          ./services/builder/nix/flake-module.nix
          ./image/nix/flake-module.nix
        ];

        # The operator's declared linux builder (services/builder/nix/darwin.nix)
        # — imported by the operator's own nix-darwin flake; activation is that
        # flake's deliberate step, documented in the module's header.
        flake.darwinModules.builder = ./services/builder/nix/darwin.nix;
      }
    );
}
