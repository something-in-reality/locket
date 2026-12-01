# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names: the packages, the
# dev shell, the formatter and the checks `nix flake check` builds.
{ inputs, self, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    {
      config,
      lib,
      pkgs,
      system,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
      inherit (pkgs.stdenv) hostPlatform;

      # The release version. Cargo's is `0.0.0`, so a release leaves the lock and the manifests, and
      # with them the dependency build, as they were.
      version = "0.65.0";

      # The workspace's Cargo sources, the fixtures its tests read, and the compiler messages its
      # compile-fail tests expect.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          (lib.fileset.fileFilter (file: file.hasExt "stderr") ../crates)
          ./exports.py
          ./schema.nix
          ./exports.allowed
          ../crates/nix/tests
          ../crates/build/tests
          ../crates/declaration/tests
          ../tests/cluster
        ];
      };
      # The OpenSSH exec runs, `ssh` and `sshd`: built with its configuration directory in the
      # store, where `pkgs.openssh` reads /etc/ssh. The `exec` crate names it at compile time, so
      # it is in the closure of every build that links it.
      openssh = pkgs.opensshPackages.openssh;

      commonArgs = {
        inherit src;
        strictDeps = true;
        env.BELMONT_OPENSSH = openssh;
      };
      args = commonArgs // {
        cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      };

      # The workspace member `pname`'s binary, with `env` in its build environment and `passthru`
      # beside it, and its bash, fish and zsh completions, which the binary prints under
      # `COMPLETE=<shell>`.
      binary =
        pname: env: passthru:
        craneLib.buildPackage (
          args
          // {
            inherit pname version passthru;
            env = args.env // env // { BELMONT_VERSION = version; };
            cargoExtraArgs = "-p ${pname}";
            doCheck = false;
            nativeBuildInputs = [ pkgs.installShellFiles ];
            postInstall = lib.optionalString (pkgs.stdenv.buildPlatform.canExecute hostPlatform) ''
              installShellCompletion --cmd ${pname} \
                --bash <(COMPLETE=bash $out/bin/${pname}) \
                --fish <(COMPLETE=fish $out/bin/${pname}) \
                --zsh <(COMPLETE=zsh $out/bin/${pname})
            '';
            meta = {
              mainProgram = pname;
              description = "Run your NixOS machines, your Mac and your service accounts from one declared directory";
              homepage = "https://github.com/something-in-reality/belmont";
              license = [
                lib.licenses.mit
                lib.licenses.asl20
              ];
              platforms = lib.platforms.linux ++ lib.platforms.darwin;
            };
          }
        );

      # The package's NixOS tests, in `passthru.tests` as nixpkgs holds a package's: outside the
      # checks, each built by name.
      tests = lib.optionalAttrs (hostPlatform.isLinux && hostPlatform.isx86_64) {
        cluster = import ./tests/cluster.nix {
          inherit self inputs pkgs;
          belmont = binary "belmont" { } { };
        };
      };

      # The programs the tests run.
      tools = [ pkgs.nix ];

      # The base system of this platform, as the checks compose it.
      base = self.lib.compose (
        lib.importTOML ../tests/cluster/configuration/base.toml // { platform = system; }
      ) ../tests/cluster/infrastructure { inherit (inputs) nixpkgs; };
    in
    {
      packages =
        lib.optionalAttrs hostPlatform.isDarwin {
          # The launcher launchd runs as a Mac's daemon `belmont`, built by `launcher-nixpkgs` alone,
          # so neither its store path nor its bytes change with the cluster's nixpkgs or with
          # belmont.
          launcher =
            inputs.launcher-nixpkgs.legacyPackages.${system}.runCommandCC "belmont-launcher"
              { meta.mainProgram = "belmont-launcher"; }
              ''
                mkdir -p $out/bin
                $CC -O2 -Wall -Werror -o $out/bin/belmont-launcher ${./darwin/launcher.c}
              '';
        }
        // {
          default = config.packages.belmont;
          # The `belmont` command.
          belmont = binary "belmont" { } { inherit tests; };
        };

      # The toolchain, cargo-nextest, and the inputs of the checks that run the workspace's tests
      # and its export walk.
      devShells.default = craneLib.devShell {
        checks = {
          inherit (config.checks) nextest;
        }
        // lib.optionalAttrs hostPlatform.isLinux { inherit (config.checks) exports; };
        packages = [ pkgs.cargo-nextest ];
        env.BELMONT_OPENSSH = openssh;
      };

      checks = {
        inherit (config.packages) belmont;
        clippy = craneLib.cargoClippy (
          args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );
        # clippy reads only the clippy.toml nearest a crate and merges none, so a crate's own file
        # replaces the root's for that crate: it restates every rule of the root's.
        clippy-toml =
          pkgs.runCommand "clippy-toml"
            {
              src = lib.fileset.toSource {
                root = ../.;
                fileset = lib.fileset.fileFilter (
                  file:
                  lib.elem file.name [
                    "clippy.toml"
                    ".clippy.toml"
                  ]
                ) ../.;
              };
            }
            ''
              cd "$src"
              rules=$(grep -o 'path = "[^"]*"' clippy.toml | sort)
              find . \( -name clippy.toml -o -name .clippy.toml \) -print |
                while read -r file; do
                  missing=$(comm -23 <(echo "$rules") <(grep -o 'path = "[^"]*"' "$file" | sort))
                  if [ -n "$missing" ]; then
                    echo "expected $file to restate every rule of the workspace's clippy.toml, which it replaces for its crate; it lacks:" $missing >&2
                    exit 1
                  fi
                done
              touch "$out"
            '';
        nextest = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
            nativeBuildInputs = tools;
          }
        );
        doctest = craneLib.cargoDocTest args;
        # The code map's order: deny.toml names, for each crate of the workspace, the crates that
        # may depend on it. A ban that matches no crate reports its wrappers unused, and fails. A
        # running host reads no declaration: `daemon` is a dependent of neither `declaration`,
        # `build` nor `provision`.
        deny = craneLib.cargoDeny (
          commonArgs
          // {
            cargoDenyChecks = "--deny unused-wrapper bans";
          }
        );
      }
      // lib.optionalAttrs hostPlatform.isLinux {
        # Every export another crate uses, or one nix/exports.allowed lists with the reason its
        # rustdoc states: rustdoc's JSON of each library crate, walked by nix/exports.py, against
        # rust-analyzer's SCIP index of the workspace. Linux's, where every binary's code compiles.
        exports = craneLib.mkCargoDerivation (
          args
          // {
            pnameSuffix = "-exports";
            nativeBuildInputs = [
              pkgs.python3
              pkgs.scip
            ];
            buildPhaseCargoCommand = ''
              for manifest in crates/*/Cargo.toml; do
                RUSTC_BOOTSTRAP=1 cargo rustdoc --manifest-path "$manifest" --lib --all-features \
                  -- -Zunstable-options --output-format json
              done
              echo '{"cargo": {"features": "all"}}' > "$TMPDIR/rust-analyzer.json"
              rust-analyzer scip . --config-path "$TMPDIR/rust-analyzer.json" --output target/index.scip
              scip print --json target/index.scip > target/index.json
              python3 -I nix/exports.py . target/doc target/index.json nix/exports.allowed
            '';
            installPhaseCommand = "mkdir -p $out";
          }
        );
        # The base system of this platform, composed over the test cluster's infrastructure from the
        # configuration build renders of it, with this flake's nixpkgs as the cluster's.
        base = base.config.system.build.toplevel;
        # The configuration is read-only: a module that sets any of it, a role, a user, a file,
        # fails to evaluate, and the base system evaluates without one.
        configuration =
          let
            evaluates =
              module:
              (builtins.tryEval (
                builtins.deepSeq (base.extendModules { modules = [ module ]; }).config.belmont true
              )).success;
          in
          assert evaluates { };
          assert !evaluates { belmont.process.roles = [ "log" ]; };
          assert !evaluates { belmont.users = [ "mallory" ]; };
          assert !evaluates { belmont.files = [ ]; };
          assert !evaluates { belmont.membership.name = "other"; };
          pkgs.emptyFile;
        # A guest's shares, on declaration's fixture guest: each mounts at its path below its
        # user's home, and the directory above the nested one is that user's. The guest serves the
        # home of each user it shares with its hypervisor, to the hypervisor alone, as that user;
        # the base system serves none.
        shares =
          let
            guest =
              (self.lib.compose (
                lib.importTOML ../crates/build/tests/configuration/dev-3.toml // { platform = system; }
              ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs; }).config;
            parents = guest.systemd.tmpfiles.settings."10-belmont-shares";
            samba = guest.services.samba.settings;
          in
          assert guest.fileSystems."/home/dyl/.config/belmont".fsType == "virtiofs";
          assert guest.fileSystems ? "/home/dyl/code";
          assert lib.attrNames parents == [ "/home/dyl/.config" ];
          assert parents."/home/dyl/.config".d.user == "dyl";
          assert parents."/home/dyl/.config".d.group == "users";
          assert samba.dyl.path == "/home/dyl";
          assert samba.dyl."force user" == "dyl";
          assert samba.global."hosts allow" == "_gateway";
          assert lib.elem 445 guest.networking.firewall.allowedTCPPorts;
          assert !base.config.services.samba.enable;
          pkgs.emptyFile;
        # A NixOS host's system installs its membership, which this check builds, at
        # /etc/belmont/cluster.toml; the base system belongs to no cluster and installs none.
        membership =
          let
            host =
              (self.lib.compose (
                lib.importTOML ../crates/build/tests/configuration/dev-5.toml // { platform = system; }
              ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs; }).config;
          in
          assert !(base.config.environment.etc ? "belmont/cluster.toml");
          host.environment.etc."belmont/cluster.toml".source;
      }
      // lib.optionalAttrs hostPlatform.isDarwin {
        # The darwin host of declaration's fixture cluster on this platform, composed from the
        # configuration build renders of it, with this flake's nixpkgs and nix-darwin as the
        # cluster's; its system installs its membership at /etc/belmont/cluster.toml, runs its
        # process as its primary user, the launcher's child `belmont daemon laptop --config`,
        # logging to that user's ~/Library/Logs, and lets that user run the switch's commands as
        # root without a password.
        darwin =
          let
            host =
              (self.lib.compose (
                lib.importTOML ../crates/build/tests/configuration/laptop.toml // { platform = system; }
              ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs nix-darwin; }).config;
            daemon = host.launchd.daemons.belmont.serviceConfig;
            command = lib.last daemon.ProgramArguments;
            rule = ''dyl ALL = (root) NOPASSWD: /nix/store/*/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set /nix/store/*, /nix/store/*/activate ""'';
          in
          assert host.environment.etc."belmont/cluster.toml".enable;
          assert daemon.Label == "org.nixos.belmont";
          assert daemon.UserName == "dyl";
          assert lib.hasInfix "-belmont-launcher/bin/belmont-launcher /nix/store/" command;
          assert lib.hasInfix "/bin/belmont daemon laptop --config /nix/store/" command;
          assert daemon.StandardErrorPath == "/Users/dyl/Library/Logs/belmont.log";
          assert lib.elem rule (lib.splitString "\n" host.security.sudo.extraConfig);
          assert lib.hasInfix "/usr/sbin/visudo -c" host.system.checks.text;
          host.system.build.toplevel;
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = craneLib.rustfmt;
        };
        # The declaration crate's fixture: its bytes are hashed into the lock committed beside it.
        settings.global.excludes = [ "crates/declaration/tests/fixture/**" ];
      };
    };
}
