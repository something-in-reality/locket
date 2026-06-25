# palm — the tool. Reads a cluster-data repo (the `data` input; the CLI wires
# it on every invocation) and produces machines from it.
#
# The flake is one module per job, each with a clean edge: nix/toolchain.nix
# (palm's native build foundation), nix/host.nix (palmd + palm + the relay
# binary), nix/fleet.nix (the nixosConfigurations), nix/bootstrap.nix (the
# cloud seed image). This file declares inputs and wires those modules
# together.
#
# nix/template.nix is the wasm-component app template; palm exports it as
# flakeModules.app for `palm new` but builds no app itself, so it does not
# import it.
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

        templateModule = import ./nix/template.nix {
          inherit (inputs) rust-overlay crane treefmt-nix;
        };

        # The scaffold template, defined once and aliased to `default` so
        # `nix flake init -t <palm>` and `<palm>#app` never drift apart.
        appTemplate = {
          path = ./templates/app;
          description = "A 012 application — a wasm component on the palm template";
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
          ./nix/bootstrap.nix
        ];

        # The template, as every 012 application consumes it. `nix flake init
        # -t <palm>#app` copies a minimal app whose name lives in one place
        # (app012.name); the crate and WIT package stay generic.
        flake.flakeModules.app = templateModule;
        flake.templates.app = appTemplate;
        flake.templates.default = appTemplate;
      }
    );
}
