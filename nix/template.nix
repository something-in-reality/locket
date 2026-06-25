# The 012 application template, as a flake-parts module: one toolchain, one
# source filter, one component package, one check set — the shape every
# scaffolded app builds through. palm exports this as `flakeModules.app` for
# `palm new` to consume; palm itself builds no app, so it no longer imports
# this (its native toolchain is nix/toolchain.nix). The template is a single
# artifact, distributed by import, never by copy.
#
# The function argument captures palm's own inputs, so consumers declare
# only `palm` (plus nixpkgs/flake-parts follows) and inherit the rest.
{
  rust-overlay,
  crane,
  treefmt-nix,
}:
{
  lib,
  flake-parts-lib,
  inputs,
  ...
}:
{
  imports = [ treefmt-nix.flakeModule ];

  options.perSystem = flake-parts-lib.mkPerSystemOption (
    { config, ... }:
    {
      options.app012 = {
        name = lib.mkOption {
          type = lib.types.str;
          description = "Application name; the component lands at lib/<name>.wasm.";
        };
        crate = lib.mkOption {
          type = lib.types.str;
          default = config.app012.name;
          description = "Cargo package built as the component.";
        };
        devPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [ ];
          description = "Packages added to the dev shell beside the toolchain.";
        };
        testEnv = lib.mkOption {
          type = lib.types.attrsOf lib.types.str;
          default = { };
          description = "Environment present while the nextest check runs.";
        };
        keepSources = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          description = "Path regexes kept in the source beside cargo files and .wit.";
        };
        lib = lib.mkOption {
          type = lib.types.attrsOf lib.types.raw;
          internal = true;
          description = "The shape's internals (toolchain, craneLib, args) for extra packages.";
        };
      };
    }
  );

  config.perSystem =
    { config, system, ... }:
    let
      cfg = config.app012;
      pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      wasmTarget = "wasm32-wasip2";
      toolchain = pkgs.rust-bin.stable."1.96.0".minimal.override {
        extensions = [
          "rustfmt"
          "clippy"
          "rust-analyzer"
        ];
        targets = [ wasmTarget ];
      };
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

      # One arg set feeds the dep cache, the package, and the checks, so
      # adding build inputs can never desync them. The filter keeps .wit
      # files (wit-bindgen reads them at compile time) and any app-declared
      # extras beside the cargo sources.
      srcFilter =
        path: type:
        (builtins.match ".*\\.wit$" path != null)
        || (builtins.any (re: builtins.match re path != null) cfg.keepSources)
        || (craneLib.filterCargoSources path type);
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          filter = srcFilter;
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      args = commonArgs // {
        inherit cargoArtifacts;
      };

      component = craneLib.buildPackage (
        commonArgs
        // {
          pname = cfg.name;
          cargoExtraArgs = "-p ${cfg.crate}";
          CARGO_BUILD_TARGET = wasmTarget;
          doCheck = false;
          installPhaseCommand = ''
            mkdir -p $out/lib
            cp target/${wasmTarget}/release/${lib.replaceStrings [ "-" ] [ "_" ] cfg.crate}.wasm \
              $out/lib/${cfg.name}.wasm
          '';
        }
      );
    in
    {
      _module.args.pkgs = pkgs;

      app012.lib = {
        inherit
          toolchain
          craneLib
          commonArgs
          args
          ;
      };

      packages.${cfg.name} = component;
      packages.default = lib.mkDefault component;

      devShells.default = pkgs.mkShell {
        packages = [
          toolchain
          pkgs.cargo-nextest
        ]
        ++ cfg.devPackages;
      };

      checks = {
        nextest = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
          }
          // cfg.testEnv
        );

        clippy = craneLib.cargoClippy (
          args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt.enable = true;
        programs.taplo.enable = true;
      };
    };
}
