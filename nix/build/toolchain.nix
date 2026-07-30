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

      # The names and addresses a member's units spell — protocol/'s own copy,
      # read here by the gates that assert one.
      machine = builtins.fromJSON (builtins.readFile ../../protocol/machine.json);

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
          # filterCargoSources drops non-Rust files; seven sets the build
          # reads must survive it: the WIT bindgen compiles, the `.proto`
          # schemas protocol's build script compiles, image/tests' ESP
          # credential `checks.credential-envelope` puts through systemd,
          # palm/tests' rendered documents its snapshots hold,
          # protocol/pool.json and protocol/machine.json — the two documents
          # nix reads and a pinning test holds the constants to — and the
          # compose fixture, which is one data repo palm's tests resolve and
          # hash whole, `.nix` fragments and sealed files included.
          filter =
            path: type:
            (lib.hasSuffix ".wit" path)
            || (lib.hasSuffix ".proto" path)
            || (lib.hasInfix "/image/tests/" path)
            || (lib.hasInfix "/palm/tests/" path)
            || (lib.hasSuffix "/protocol/pool.json" path)
            || (lib.hasSuffix "/protocol/machine.json" path)
            || (lib.hasInfix "/nix/tests/compose/" path)
            || craneLib.filterCargoSources path type;
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      args = commonArgs // {
        inherit cargoArtifacts;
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
            # `gcloud auth application-default login` is what puts the ADC
            # credential where the cloud arm's REST calls read it.
            pkgs.google-cloud-sdk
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
              object = [ "9630db08090ddada401d782ccb4c6d219f4dd97d57c79a5a4b2d24658efe6ac5" ];
            };
            # A builder's public signing half in trusted-public-keys form,
            # shaped as `builder::sign::public_key` renders it. A constant,
            # like the endpoint ids above: what this gate proves is
            # pass-through — the value handed to composeLock reaches every
            # member's trusted keys and the builder duty's own config
            # whole. That the value palm derives from the seed is the one a
            # builder derives from its credential is proved in Rust, by
            # palm/src/seed.rs's `the_trusted_key_is_the_builders_own`.
            trusted = [
              "belmont-fixture-metal:ljDbCAkN2tpAHXgsy0xtIZ9N2X1Xx5paSy0kZY7+asU="
            ];
            composed = inputs.self.lib.composeLock {
              lock = pinned;
              inherit topology trusted;
            };
            # The three attrs palm builds: the toplevel a deploy names, and
            # the uki and pool `palm build` assembles a disk from.
            drvPaths = lib.concatLists (
              lib.mapAttrsToList (_: host: [
                host.config.system.build.toplevel.drvPath
                host.config.system.build.uki.drvPath
                host.config.system.build.pool.drvPath
              ]) composed
            );
            # What every member carries, whatever it holds: the daemon's
            # unit, the closure's word on where the log is, the builder's
            # trusted half, and the opener — a real unit with its tmpfs
            # root, ordered before every consumer of an opened path and
            # required by each of them, over sealed files that each declare
            # owner and group. Both units read the boot credential by the
            # document's name, so a units sweep that drops the read or renames
            # it fails here rather than on the machine.
            memberRender =
              name:
              let
                host = composed.${name}.config;
                daemon = host.systemd.services."belmont-nixos";
                opener = host.systemd.services."belmont-secrets";
              in
              assert host.systemd.services ? "belmont-nixos";
              assert host.belmont.topology.log == topology.log;
              assert lib.elem (lib.head trusted) host.nix.settings.extra-trusted-public-keys;
              assert daemon.serviceConfig.LoadCredentialEncrypted == machine.credential;
              assert lib.elem machine.mesh-port host.networking.firewall.allowedUDPPorts;
              assert lib.elem "http://${machine.cache}" host.nix.settings.extra-substituters;
              assert opener.serviceConfig.Type == "oneshot";
              assert opener.serviceConfig.LoadCredentialEncrypted == machine.credential;
              assert lib.all (unit: lib.elem unit opener.before && lib.elem unit opener.requiredBy) [
                "belmont-nixos.service"
                "nix-daemon.service"
                "nix-optimise.service"
                "sshd.service"
              ];
              assert lib.any (lib.hasPrefix "d /run/belmont-secrets ") host.systemd.tmpfiles.rules;
              assert host.belmont.secrets != [ ];
              assert lib.all (s: lib.hasPrefix "/run/belmont-secrets/" s.target) host.belmont.secrets;
              # One carrier: every host, wherever it is placed, boots the
              # same way off the same layout — UEFI through systemd-stub, the
              # ESP and the pool the lock declares, and a kernel that speaks
              # on a serial port from its first line.
              assert host.boot.loader.systemd-boot.enable;
              assert host.boot.initrd.systemd.enable;
              assert host.fileSystems."/boot".device == "/dev/disk/by-partlabel/esp";
              assert lib.elem "bind" host.fileSystems."/nix".options;
              assert lib.any (lib.hasPrefix "console=tty") host.boot.kernelParams;
              # The persisted paths stage 2 is too late for bind in the initrd,
              # and their sources are made before they mount: the uid/gid map
              # the first activation writes lands on the pool, not on the tmpfs
              # root a second boot shadows.
              assert
                let
                  sources = host.boot.initrd.systemd.services."belmont-persist-sources";
                in
                sources.enable
                && lib.elem "initrd-nixos-activation.service" sources.requiredBy
                && lib.all (unit: lib.elem unit sources.before) [
                  "sysroot-var-lib-nixos.mount"
                  "sysroot-var-log.mount"
                ];
              true;

            # The log host: the broker bound where its client dials it, and the
            # root credential it reads from a path something writes — rendered
            # by a unit that asks for the boot credential by the document's
            # name.
            logRender =
              let
                host = composed.metal.config;
              in
              assert host.systemd.services ? "belmont-log";
              assert host.systemd.services ? "belmont-log-credential";
              assert host.systemd.services."belmont-log".environment.IGGY_TCP_ADDRESS == machine.log;
              assert host.systemd.services."belmont-log".serviceConfig.EnvironmentFile == "/run/belmont-log/env";
              assert lib.elem "belmont-log-credential.service" host.systemd.services."belmont-log".after;
              assert
                host.systemd.services."belmont-log-credential".serviceConfig.LoadCredentialEncrypted
                == machine.credential;
              true;

            # The object host: the lock's retention window rendered, and the
            # blobs no member can fetch back kept across a reboot.
            objectRender =
              let
                host = composed.worker.config;
              in
              assert host.belmont.object.grace-days == 7;
              assert lib.elem "/var/lib/belmont-object" (map (p: p.directory) host.belmont.persist);
              true;

            # The builder host's render, asserted: the emulation set is
            # derived (every lock system but its own), the lock's knobs
            # reach nix.settings, and the duty's gate and environment — the
            # declared remote and the belmont source — are present. The
            # object host holds no builder duty, so the gate reads an
            # absence too: placement selects, and nothing else does.
            builderRender =
              assert composed.metal.config.boot.binfmt.emulatedSystems == [ "x86_64-linux" ];
              assert composed.metal.config.nix.settings.max-jobs == 2;
              assert composed.metal.config.nix.settings.cores == 4;
              assert composed.metal.config.belmont.builder.repo == "https://github.com/012-dev/fixture.git";
              # The trusted set reaches the duty whole, by the channel the
              # topology takes: a builder derives only its own secret, so
              # the other builders' public halves are the closure's word.
              assert composed.metal.config.belmont.builder.trusted == trusted;
              assert composed.metal.config.systemd.services.belmont-nixos.environment ? BELMONT_FLAKE;
              assert !(composed.worker.config.systemd.services.belmont-nixos.environment ? BELMONT_FLAKE);
              true;

            # The cloud guest, asserted where it matters: a headless machine
            # whose only out-of-band door is the serial console has to reach
            # it from the kernel's first line, and the cmdline that carries
            # that rides *inside the UKI* — so the assertion is on the line
            # systemd-stub embeds, not on the option that feeds it. The
            # platform's virtio disk is the other half; nothing else about
            # this host differs from metal, and nothing reads the provider's
            # metadata, because the credential is inside the image.
            cloudRender =
              let
                host = composed.tenant.config;
              in
              assert lib.elem "console=ttyS0,115200" host.boot.kernelParams;
              assert lib.hasInfix "console=ttyS0,115200" host.boot.uki.settings.UKI.Cmdline;
              assert lib.all (m: lib.elem m host.boot.initrd.availableKernelModules) [
                "virtio_blk"
                "virtio_scsi"
              ];
              assert !(host.systemd.services ? "google-guest-agent");
              # Placement selects the plane's modules too, and this host holds
              # none of them: no log broker, no object store, no builder duty.
              assert !(host.systemd.services ? "belmont-log");
              true;

            # The image a cloud host's entry records is palm's alone, and
            # nix must never read it. If composition depended on it, the disk
            # built from a lock would change the image name recorded in that
            # lock, which would change the disk — the two would chase each
            # other and every apply would plan a replacement. Proved by
            # construction: the same lock with an image stamped on a host
            # composes to the identical derivations.
            imageIsPalmsAlone =
              let
                stamped = inputs.self.lib.composeLock {
                  inherit topology trusted;
                  lock = pinned // {
                    hosts = pinned.hosts // {
                      tenant = pinned.hosts.tenant // {
                        image = {
                          name = "belmont-fixture-tenant-0123456789abcdef";
                          size-gb = 3;
                        };
                      };
                    };
                  };
                };
                host = stamped.tenant.config.system.build;
                same = composed.tenant.config.system.build;
              in
              assert host.toplevel.drvPath == same.toplevel.drvPath;
              assert host.uki.drvPath == same.uki.drvPath;
              assert host.pool.drvPath == same.pool.drvPath;
              true;

            # Log transition (049) propagates: a cluster naming a different
            # log host composes to a different closure, so relocating the
            # role reaches every member as an ordinary deploy.
            relocated = inputs.self.lib.composeLock {
              lock = pinned;
              inherit trusted;
              topology = topology // {
                log = [ "9630db08090ddada401d782ccb4c6d219f4dd97d57c79a5a4b2d24658efe6ac5" ];
              };
            };
            logTransition =
              assert
                relocated.metal.config.system.build.toplevel.drvPath
                != composed.metal.config.system.build.toplevel.drvPath;
              assert
                relocated.worker.config.system.build.toplevel.drvPath
                != composed.worker.config.system.build.toplevel.drvPath;
              true;
          in
          builtins.addErrorContext
            (
              "the lock palm writes is not a lock compose can read — "
              + "nix/tests/compose/clusters/fixture/cluster.lock is the lock palm/tests/resolve.rs "
              + "asserts resolve authors, and lib.composeLock must interpret it; a break here is "
              + "discovered after `palm apply` has made a rev truth"
            )
            (
              builtins.deepSeq [
                drvPaths
                (map memberRender (lib.attrNames composed))
                logRender
                objectRender
                builderRender
                cloudRender
                imageIsPalmsAlone
                logTransition
              ] (pkgs.runCommand "lock-composes" { } "touch $out")
            );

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
        # `image/tests/belmont` is the payload systemd must lay under that
        # name for the daemon. `--name=` is the check that matters alongside
        # the tag, and it is asked here by the document every unit's
        # LoadCredentialEncrypted= is rendered from: systemd validates the name
        # the envelope embeds against it, so assembly's envelope, the fixture's
        # stem and every unit's read are one name. Under `fakeroot` because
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
              fakeroot systemd-creds decrypt --name=${machine.credential} \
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
