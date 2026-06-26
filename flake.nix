# palm — the tool. Reads a cluster-data repo (the `data` input; the CLI wires
# it on every invocation) and produces machines from it.
#
# The flake is one module per job, each with a clean edge: nix/toolchain.nix
# (palm's native build foundation), nix/host.nix (palmd + palm + the relay
# binary), nix/fleet.nix (the nixosConfigurations), nix/image.nix (the cloud
# seed image). This file declares inputs and wires those modules together.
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
      { ... }:
      let
        toolchainModule = import ./nix/toolchain.nix {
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
          ./nix/host.nix
          ./nix/fleet.nix
          ./nix/image.nix
        ];
      }
    );
}
