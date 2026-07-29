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
          # filterCargoSources drops non-Rust files; five sets the build
          # reads must survive it: the WIT bindgen compiles, the `.proto`
          # schemas protocol's build script compiles, image/tests' ESP
          # credential `checks.credential-envelope` puts through systemd,
          # palm/tests' rendered documents its snapshots hold, and
          # protocol/pool.json — the pool contract its pinning test reads.
          filter =
            path: type:
            (lib.hasSuffix ".wit" path)
            || (lib.hasSuffix ".proto" path)
            || (lib.hasInfix "/image/tests/" path)
            || (lib.hasInfix "/palm/tests/" path)
            || (lib.hasSuffix "/protocol/pool.json" path)
            || craneLib.filterCargoSources path type;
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
      # The template app: one derivation feeding both the replay check and the
      # loop proof's component. `src` is a path literal — buildApp's fileset
      # demands a path value.
      templateApp = inputs.self.lib.buildApp {
        inherit system;
        src = ../../template/app;
      };

      # What the cross-machine proofs need from outside the workspace: a log
      # node to spawn and the real component to load. The dev shell and
      # `checks.nextest` carry the same set, so a bare `cargo nextest run` and
      # the gate run the same suite — no test is ignored in one and not the
      # other. Ephemeral postgres comes from PATH, so it rides
      # `nativeBuildInputs` instead.
      crossMachine = {
        IGGY_SERVER = "${config.packages.iggy-server}/bin/iggy-server";
        RUNTIME_TEST_COMPONENT = "${templateApp.component}/lib/app-template.wasm";
        RUNTIME_TEST_CONTRACT = "${templateApp.contract}";
      };
    in
    {
      _module.args.pkgs = pkgs;

      palmBuild = {
        inherit craneLib args;
        cross = lib.mapAttrs (t: _: crossFor t) (lib.filterAttrs (s: _: s != system) crossPkgsFor);
      };

      devShells.default = pkgs.mkShell (
        crossMachine
        // {
          packages = [
            toolchain
            pkgs.cargo-nextest
            pkgs.wasm-tools
            pkgs.sccache
            # The cloud arm shells out to it, the way it shells out to nix.
            pkgs.opentofu
            # initdb and postgres, for the tests that start an ephemeral one.
            pkgs.postgresql
          ];
          # One warm compiler cache under every checkout; targets stay per-worktree.
          RUSTC_WRAPPER = "sccache";
        }
      );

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
        # The whole suite, the cross-machine proofs included: a scratch broker,
        # an ephemeral postgres and paired iroh endpoints all live on the
        # sandbox's loopback. Nothing is `#[ignore]`d, so this check and a bare
        # `cargo nextest run` in the dev shell are the same run.
        nextest = craneLib.cargoNextest (
          args
          // crossMachine
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
            nativeBuildInputs = [ pkgs.postgresql ];
          }
        );

        clippy = craneLib.cargoClippy (
          args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );

        # A fragment defining one option in both classes must yield both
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
                (route.classed {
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
        # fixture is the lock `palm/tests/resolve.rs` asserts resolve
        # authors, carried through the one interpreter to every host's
        # toplevel. Both architectures, so both are reached. Evaluation only
        # — forcing `drvPath` instantiates, never builds. It is the one gate
        # whose absence is discovered after `palm apply` has made a rev
        # truth.
        lock-composes =
          let
            lock = builtins.fromJSON (builtins.readFile ../tests/compose/clusters/fixture/cluster.lock);
            # What palm injects at build time: the committed lock carries
            # hashes alone, the build supplies the paths it re-materialised,
            # and fetchTree verifies one against the other. The nixpkgs node
            # is overridden the same way, so the gate evaluates against the
            # flake's own nixpkgs instead of the network. BLESS=1 through
            # palm/tests/resolve.rs re-authors an edited fixture.
            roots = builtins.path {
              name = "source";
              path = ../tests/compose;
              filter = path: _: baseNameOf path != "clusters";
            };
            pinned = lock // {
              tree = lock.tree // {
                path = "${roots}";
              };
              nixpkgs = {
                type = "path";
                path = "${inputs.nixpkgs.outPath}";
                inherit (inputs.nixpkgs) narHash;
              };
            };
            # Fixture endpoint ids: shaped like the real thing, derived from
            # nothing — the option is typed, the daemon is not here to dial.
            topology = {
              log = [ "1507cbdb419dedfe77a65f34cdf80c6f9a2e324a6751aec8f538a5b6e9b8e849" ];
              object = [ ];
            };
            # The three attrs palm builds: the toplevel a deploy names, and
            # the uki and pool `palm build` assembles a disk from.
            drvPaths = lib.concatLists (
              lib.mapAttrsToList
                (_: host: [
                  host.config.system.build.toplevel.drvPath
                  host.config.system.build.uki.drvPath
                  host.config.system.build.pool.drvPath
                ])
                (
                  inputs.self.lib.composeLock {
                    lock = pinned;
                    inherit topology;
                  }
                )
            );
          in
          builtins.addErrorContext (
            "the lock palm writes is not a lock compose can read — "
            + "nix/tests/compose/clusters/fixture/cluster.lock is the lock palm/tests/resolve.rs "
            + "asserts resolve authors, and lib.composeLock must interpret it; a break here is "
            + "discovered after `palm apply` has made a rev truth"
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
        # host on every landing.
        template-replay = templateApp.checks.replay;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # The credential a machine is born knowing itself by, read by the
        # implementation that reads it at boot. `image/tests/belmont.cred` is
        # what assembly writes into ESP:/loader/credentials/ — the image
        # crate's own test holds it equal to that, byte for byte — and
        # `image/tests/belmont` is the payload systemd must lay under
        # `belmont` for the daemon. `--name=` is the check that matters
        # alongside the tag: the name the envelope embeds is validated against
        # the file's stem, so it must be the name the unit's
        # LoadCredentialEncrypted= asks for. Under `fakeroot` because
        # systemd-creds routes a non-root caller through
        # io.systemd.Credentials, and a build has no broker to reach.
        credential-envelope =
          pkgs.runCommand "credential-envelope"
            {
              nativeBuildInputs = [
                pkgs.systemd
                pkgs.fakeroot
              ];
            }
            ''
              fakeroot systemd-creds decrypt --name=belmont \
                ${inputs.self}/image/tests/belmont.cred payload
              cmp ${inputs.self}/image/tests/belmont payload
              touch $out
            '';
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt.enable = true;
      };
    };
}
