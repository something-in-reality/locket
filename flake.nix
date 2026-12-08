{
  description = "Run your machines and accounts";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    # The nix-darwin the darwin check composes with.
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The home-file linker each host's users' files are placed by.
    hjem = {
      url = "github:feel-co/hjem";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # What binds each path a host keeps from /pool onto its tmpfs root.
    impermanence = {
      url = "github:nix-community/impermanence";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "";
    };
    # What runs a Mac's guests, and the module a guest imports.
    hypervisor = {
      url = "github:something-in-reality/hypervisor";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
      inputs.crane.follows = "crane";
    };
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
    # The nixpkgs that builds a Mac's launcher, at one revision and followed by none: macOS names
    # a privacy permission's program by its path and by the hash of its code, and the launcher's
    # change only with this revision or its source.
    launcher-nixpkgs.url = "github:nixos/nixpkgs/f9a75f41be3a74eab55d3a7679d34ad6cc0da977";
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The base image of each Linux platform the release of a tag `image-<n>` holds,
    # `packages.<system>.image`, as `image-<system>`: the `locket` package's `LOCKET_IMAGES`.
    image-aarch64-linux = {
      url = "file+https://github.com/something-in-reality/locket/releases/download/image-2/base-aarch64-linux.raw.zst";
      flake = false;
    };
  };

  outputs =
    inputs@{ flake-parts, self, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      # What builds, checks and develops locket, and its base image.
      imports = [
        ./nix/package.nix
        ./nix/checks.nix
        ./nix/dev.nix
        ./nix/image.nix
      ];
      flake = {
        # What a locket's files evaluate through.
        lib = import ./nix/lib { inherit self; };
        # A host's kernel, on NixOS and on a Mac.
        nixosModules.default = import ./nix/modules/nixos.nix { inherit self; };
        darwinModules.default = import ./nix/modules/darwin.nix { inherit self; };
      };
    };
}
