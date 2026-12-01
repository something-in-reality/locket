# The checks `nix flake check` builds: the workspace's, through crane, and the evaluations of the
# modules and of the systems they compose.
{ inputs, self, ... }:
{
  perSystem =
    {
      config,
      lib,
      pkgs,
      system,
      workspace,
      ...
    }:
    let
      inherit (pkgs.stdenv) hostPlatform;
      inherit (workspace) craneLib commonArgs args;

      # The programs the tests run.
      tools = [ pkgs.nix ];

      # The base system of this platform, as the checks compose it.
      base = self.lib.compose (
        lib.importTOML ../tests/cluster/configuration/base.toml // { platform = system; }
      ) ../tests/cluster/infrastructure { inherit (inputs) nixpkgs; };
    in
    {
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
    };
}
