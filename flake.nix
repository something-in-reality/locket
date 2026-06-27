# palm — the tool. It builds itself (the native binaries) and exposes the
# cluster interpreter as a function, `lib.composeLock : lock -> machines`. The
# flake is coupled to no cluster repo: the CLI applies composeLock to a lock it
# has just written, on every invocation.
#
# The flake is one module per job, each with a clean edge: nix/toolchain.nix
# (palm's native build foundation), nix/host.nix (irohd + palm + the relay
# binary), nix/fleet.nix (composeLock, the interpreter), nix/image.nix (the
# cloud seed image). This file declares inputs and wires those modules together.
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
