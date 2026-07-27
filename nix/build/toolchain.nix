# palm's native build foundation: toolchain, crane, dev shell, and the flake's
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
    { config, system, ... }:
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
        # wasip2 is the app guests' target (nix/build/app.nix), here so their
        # inner loop runs warm.
        targets = [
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

      # `nix run .#fmt` — the whole tree, in the order the gates read it:
      # cargo's own formatter for Rust, then treefmt for everything else.
      apps.fmt = {
        type = "app";
        program = lib.getExe (
          pkgs.writeShellApplication {
            name = "fmt";
            runtimeInputs = [ toolchain ];
            text = ''
              cargo fmt --all
              ${lib.getExe config.formatter}
            '';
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

        # A feature defining one option in both classes must yield both
        # definitions: the halves are merged by the module system, not by an
        # attrset update that would keep the last one alone.
        route-merge =
          let
            route = import ../route.nix { inherit lib; };
            merged = evaluated.config.environment.systemPackages;
            evaluated = lib.evalModules {
              specialArgs.pkgs = { };
              modules = [
                {
                  options.environment.systemPackages = lib.mkOption {
                    type = lib.types.listOf lib.types.str;
                    default = [ ];
                  };
                }
                (route {
                  system.environment.systemPackages = [ "from-system" ];
                  nixos =
                    { pkgs, ... }:
                    {
                      environment.systemPackages = [ "from-nixos" ];
                    };
                })
              ];
            };
          in
          assert lib.all (p: lib.elem p merged) [
            "from-system"
            "from-nixos"
          ];
          pkgs.runCommand "route-merge" { } "touch $out";

        # The lock palm writes is a lock compose can read: the committed
        # fixture is the lock `palm/tests/resolve.rs` asserts resolve emits,
        # carried through the one interpreter to every host's toplevel. Both
        # architectures and both placements, since compose forks on
        # `placement ? cloud`. Evaluation only — forcing `drvPath`
        # instantiates, never builds. It is the one gate whose absence is
        # discovered after `palm push` has made a rev truth.
        lock-composes =
          let
            lock = builtins.fromJSON (builtins.readFile ../tests/compose/cluster.lock);
            # What palm injects at build time (converge/nix.rs): the committed
            # lock carries the hash alone, the build supplies the tree it
            # re-materialised, and fetchTree verifies one against the other.
            # `nix hash path nix/tests/compose/tree` re-pins an edited fixture.
            pinned = lock // {
              pin = lock.pin // {
                path = "${../tests/compose/tree}";
              };
            };
            drvPaths = lib.mapAttrsToList (_: host: host.config.system.build.toplevel.drvPath) (
              inputs.self.lib.composeLock pinned
            );
          in
          builtins.addErrorContext (
            "the lock palm writes is not a lock compose can read — "
            + "nix/tests/compose/cluster.lock is the lock palm/tests/resolve.rs asserts resolve "
            + "emits, and lib.composeLock must interpret it; a break here is discovered after "
            + "`palm push` has made a rev truth"
          ) (builtins.deepSeq drvPaths (pkgs.runCommand "lock-composes" { } "touch $out"));

        # The template's WIT deps are a copy of the vendored source; this diff
        # is what holds the two equal.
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
      };
    };
}
