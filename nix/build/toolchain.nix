# palm's native build foundation: toolchain, crane, dev shell, and workspace
# checks. host.nix consumes `config.palmBuild`. The outer function captures
# palm's inputs; the inner is the flake-parts module.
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
        # render's proof components build here too (nix/build/render.nix); wasip2 is the
        # app guests' target (nix/build/app.nix), here so their inner loop runs warm.
        targets = [
          "wasm32-unknown-unknown"
          "wasm32-wasip2"
        ];
      };
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

      # One arg set feeds the dep cache, the packages, and the checks, so
      # adding a build input can never desync them.
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          # filterCargoSources drops non-Rust files; bindgen reads the WIT at
          # build time — keep the texts.
          filter = path: type: (lib.hasSuffix ".wit" path) || craneLib.filterCargoSources path type;
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      args = commonArgs // {
        inherit cargoArtifacts;
      };

      # The cross half: the target's codegen under this host's rustc — the
      # native answer for arches this host cannot execute (rustc dies under
      # qemu emulation). One entry per foreign system.
      crossPkgsFor = {
        "x86_64-linux" = pkgs.pkgsCross.gnu64;
        "aarch64-linux" = pkgs.pkgsCross.aarch64-multiplatform;
      };
      crossFor =
        targetSystem:
        let
          cc = crossPkgsFor.${targetSystem}.stdenv.cc;
          triple = lib.removeSuffix "-" cc.targetPrefix;
          snake = builtins.replaceStrings [ "-" ] [ "_" ] triple;
          toolchainCross = pkgs.rust-bin.stable."1.96.0".minimal.override {
            targets = [ triple ];
          };
          craneCross = (crane.mkLib pkgs).overrideToolchain toolchainCross;
          base = commonArgs // {
            CARGO_BUILD_TARGET = triple;
            "CARGO_TARGET_${lib.toUpper snake}_LINKER" = "${cc}/bin/${cc.targetPrefix}cc";
            "CC_${snake}" = "${cc}/bin/${cc.targetPrefix}cc";
            depsBuildBuild = [ cc ];
          };
        in
        {
          craneLib = craneCross;
          args = base // {
            cargoArtifacts = craneCross.buildDepsOnly base;
          };
        };
    in
    {
      _module.args.pkgs = pkgs;

      palmBuild = {
        inherit craneLib args;
        cross = lib.mapAttrs (t: _: crossFor t) (lib.filterAttrs (s: _: s != system) crossPkgsFor);
      };

      devShells.default = pkgs.mkShell {
        packages = [
          toolchain
          pkgs.cargo-nextest
          pkgs.wasm-tools
          pkgs.sccache
        ];
        # One warm compiler cache under every checkout; targets stay per-worktree.
        RUSTC_WRAPPER = "sccache";
      };

      # crane's dependency-only build: the store path a fresh worktree on the same
      # Cargo.lock substitutes instead of recompiling every dependency.
      packages.deps = cargoArtifacts;

      # Push that path to the cluster cache after a landing, so the next worktree's
      # `nix flake check` substitutes the deps. Precondition (operator, set once):
      # attic login 012 http://127.0.0.1:8090/012 <push-token>.
      apps.push-deps = {
        type = "app";
        program = lib.getExe (
          pkgs.writeShellApplication {
            name = "push-deps";
            runtimeInputs = [ pkgs.attic-client ];
            text = "attic push 012 ${cargoArtifacts}";
          }
        );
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

        # The template's stamped WIT deps are a hand-maintained copy of the
        # vendored source; no tool stamps them yet, so drift would land unseen.
        wit-template-drift = pkgs.runCommand "wit-template-drift" { } ''
          for dep in messaging postgres; do
            diff -r ${inputs.self}/wit/deps/$dep \
                    ${inputs.self}/template/app/interface/wit/deps/$dep
          done
          touch $out
        '';

        # Resolve the whole WIT home, so a broken package graph fails the gate
        # instead of a downstream bindgen.
        wit-resolve = pkgs.runCommand "wit-resolve" { nativeBuildInputs = [ pkgs.wasm-tools ]; } ''
          wasm-tools component wit ${inputs.self}/wit > $out
        '';

        # The template is the contract's proof: replay its committed tapes through the real
        # host on every landing. A path literal — buildApp's fileset demands a path value.
        template-replay =
          (inputs.self.lib.buildApp {
            inherit system;
            src = ../../template/app;
          }).checks.replay;
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt.enable = true;
        programs.taplo.enable = true;
      };
    };
}
