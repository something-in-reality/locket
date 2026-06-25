# palm's native build foundation: the rust toolchain, crane setup, dev shell,
# and workspace checks every native crate (palmd, palm, the relay) builds
# through. Extracted from the app template so the host plane (nix/host.nix)
# builds palm directly, without going through the wasm-component template
# (nix/template.nix). host.nix consumes `config.palmBuild`.
#
# The function argument captures palm's own inputs; the module wires them.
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
    { ... }:
    {
      options.palmBuild = lib.mkOption {
        type = lib.types.attrsOf lib.types.raw;
        internal = true;
        description = "The native toolchain internals (craneLib, args) the host plane builds through.";
      };
    }
  );

  config.perSystem =
    { system, ... }:
    let
      pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      toolchain = pkgs.rust-bin.stable."1.96.0".minimal.override {
        extensions = [
          "rustfmt"
          "clippy"
          "rust-analyzer"
        ];
      };
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

      # One arg set feeds the dep cache, the packages, and the checks, so
      # adding a build input can never desync them.
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          filter = craneLib.filterCargoSources;
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      args = commonArgs // {
        inherit cargoArtifacts;
      };
    in
    {
      _module.args.pkgs = pkgs;

      palmBuild = { inherit craneLib args; };

      devShells.default = pkgs.mkShell {
        packages = [
          toolchain
          pkgs.cargo-nextest
        ];
      };

      checks = {
        nextest = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
          }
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
