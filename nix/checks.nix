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
      tools = [
        pkgs.nix
        pkgs.procps
      ];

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
        nextest = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
            nativeBuildInputs = tools;
          }
        );
        doctest = craneLib.cargoDocTest args;
      }
      // lib.optionalAttrs hostPlatform.isLinux {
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
