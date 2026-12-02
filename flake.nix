{
  description = "Run your NixOS machines, your Mac and your service accounts from one declared directory";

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
  };

  outputs =
    inputs@{ flake-parts, self, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      imports = [
        ./nix/workspace.nix
        ./nix/checks.nix
        ./nix/dev.nix
        ./nix/darwin/launcher.nix
      ];
      flake.lib.compose = import ./nix/compose.nix { inherit self; };
      # The number of the form the configurations, the log's records and the hosts' processes take:
      # `belmont` refuses a cluster that locks a belmont of another schema.
      flake.lib.schema = import ./nix/schema.nix;
      # belmont's packages in a host's package set, as this flake builds them for its platform.
      flake.overlays.default = final: _: {
        inherit (self.packages.${final.stdenv.hostPlatform.system}) belmont;
      };
    };
}
