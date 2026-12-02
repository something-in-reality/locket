# The checks `nix flake check` builds, the build gate: the package and the workspace's tests,
# through crane, the formatting, and the evaluations of the modules and of the systems they
# compose. Clippy is the rapid gate's (`nix run .#test`).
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

      # The programs the tests run, and the certificate roots a TLS client reads as it is built:
      # Compute's SDK refuses to build its client where the machine has none, as in the sandbox.
      tools = [
        pkgs.nix
        pkgs.procps
        pkgs.cacert
      ];

      # The base system of this platform, as the checks compose it.
      base = self.lib.compose (
        lib.importTOML ../crates/build/tests/configuration/base.toml // { platform = system; }
      ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs; };
    in
    {
      checks = {
        inherit (config.packages) belmont;
        # Every test of the workspace, the compile-fail tests among them, then its doctests, which
        # reuse the libraries the tests built.
        tests = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass --ignore-default-filter";
            postCheck = "cargoWithProfile test --locked --doc";
            nativeBuildInputs = tools;
          }
        );
      }
      // lib.optionalAttrs hostPlatform.isLinux {
        # The base system of this platform, composed over declaration's fixture from the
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
        # user's home, and the directory above the nested one is that user's. The guest imports the
        # hypervisor's module: it serves the home of the first user it shares with its hypervisor
        # on loopback, as the share named for the guest, and its vsock socket runs belmont's
        # sshd; the base system imports none of it.
        shares =
          let
            guest =
              (self.lib.compose (
                lib.importTOML ../crates/build/tests/configuration/dev-3.toml // { platform = system; }
              ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs; }).config;
            parents = guest.systemd.tmpfiles.settings."10-belmont-shares";
            samba = guest.services.samba.settings;
            ssh = guest.systemd.services."hypervisor-ssh@".serviceConfig;
          in
          assert guest.fileSystems."/home/dyl/.config/belmont".fsType == "virtiofs";
          assert guest.fileSystems ? "/home/dyl/code";
          assert lib.attrNames parents == [ "/home/dyl/.config" ];
          assert parents."/home/dyl/.config".d.user == "dyl";
          assert parents."/home/dyl/.config".d.group == "users";
          assert guest.hypervisor.home == "dyl";
          assert samba.dev-3.path == "/home/dyl";
          assert samba.global.interfaces == "127.0.0.1";
          assert !lib.elem 445 guest.networking.firewall.allowedTCPPorts;
          assert lib.hasSuffix "/bin/belmont sshd" ssh.ExecStart;
          assert ssh.StateDirectory == "belmont";
          assert !base.config.services.samba.enable;
          assert !(base.options ? hypervisor);
          pkgs.emptyFile;
        # A host's secrets, on declaration's fixture guest, whose user `dyl` reads two: the
        # daemon's unit names none of them and waits for no network; belmont-secrets.service opens
        # them before each user's hjem activation, which links them to their place; a unit that
        # reads one starts after it, takes it as its credential, and restarts, or reloads, when
        # that secret changes, and on no other's change. A unit that names a secret the host lacks
        # fails to evaluate.
        secrets =
          let
            configuration = lib.importTOML ../crates/build/tests/configuration/dev-3.toml // {
              platform = system;
            };
            readers = {
              systemd.services.token.belmont.secrets.token = "dyl/.config/token";
              systemd.services.credentials.belmont = {
                secrets.credentials = "dyl/.config/git/credentials";
                reload = true;
              };
            };
            compose =
              configuration:
              (self.lib.compose configuration ../crates/declaration/tests/fixture {
                inherit (inputs) nixpkgs;
              }).extendModules
                { modules = [ readers ]; };
            guest = (compose configuration).config;
            # The guest with the token's sealed bytes replaced by the credentials'.
            changed =
              let
                inherit (configuration) process;
                credentials = lib.findFirst (file: file.path == ".config/git/credentials") null process.files;
                replace =
                  file: if file.path == ".config/token" then file // { inherit (credentials) secret; } else file;
              in
              (compose (
                configuration
                // {
                  process = process // {
                    files = map replace process.files;
                  };
                }
              )).config;
            unit = system: name: "${system.systemd.units."${name}.service".unit}";
            same = name: unit guest name == unit changed name;
            sealed =
              path: (lib.findFirst (file: file.path == path) null configuration.process.files).secret.sealed;
            belmont = guest.systemd.services.belmont;
            opener = guest.systemd.services.belmont-secrets;
            token = guest.systemd.services.token;
            credentials = guest.systemd.services.credentials;
            missing = (compose configuration).extendModules {
              modules = [ { systemd.services.token.belmont.secrets.other = "dyl/.config/other"; } ];
            };
          in
          assert
            toString guest.hjem.users.dyl.files.".config/token".source
            == "/run/belmont-secrets/dyl/.config/token";
          assert guest.systemd.services ? "hjem-activate@";
          assert belmont.serviceConfig.Type == "notify";
          assert !belmont.stopIfChanged;
          assert !lib.hasInfix "--secrets" belmont.serviceConfig.ExecStart;
          assert !lib.elem "belmont-secrets.service" (belmont.after ++ belmont.wants);
          assert !lib.elem "network-online.target" (belmont.after ++ belmont.wants);
          assert opener.serviceConfig.Type == "oneshot";
          assert opener.serviceConfig.RemainAfterExit;
          assert !opener.stopIfChanged;
          assert lib.elem "hjem-activate@dyl.service" opener.before;
          assert lib.elem "multi-user.target" opener.wantedBy;
          assert opener.serviceConfig.LoadCredential == "belmont:/boot/belmont";
          assert opener.serviceConfig.PrivateNetwork;
          assert opener.serviceConfig.ProtectSystem == "strict";
          assert lib.hasInfix ''/bin/belmont" "secrets" "--files" "/nix/store/''
            opener.serviceConfig.ExecStart;
          assert lib.all (reader: lib.elem "belmont-secrets.service" (reader.after ++ reader.wants)) [
            token
            credentials
          ];
          assert token.restartTriggers == [ (sealed ".config/token") ];
          assert token.reloadTriggers == [ ];
          assert token.serviceConfig.LoadCredential == [ "token:/run/belmont-secrets/dyl/.config/token" ];
          assert credentials.restartTriggers == [ ];
          assert credentials.reloadTriggers == [ (sealed ".config/git/credentials") ];
          assert credentials.serviceConfig.RefreshOnReload == "credentials";
          assert !same "token";
          assert !same "belmont-secrets";
          assert same "credentials";
          assert same "belmont";
          assert
            !(builtins.tryEval (builtins.deepSeq missing.config.systemd.services.token.restartTriggers true))
            .success;
          pkgs.emptyFile;
        # A cloud host, declaration's fixture host `dev-5` as a Compute Engine instance serving
        # ports: its firewall admits each range of its protocol, and on Arm its serial port, PL011
        # `ttyAMA0`, is a console; the base system and a host on a machine of its own admit none and
        # keep their consoles.
        cloud =
          let
            compose =
              extra:
              (self.lib.compose (
                lib.importTOML ../crates/build/tests/configuration/dev-5.toml
                // {
                  platform = system;
                }
                // extra
              ) ../crates/declaration/tests/fixture { inherit (inputs) nixpkgs; }).config;
            host = compose {
              google-cloud = true;
              ports = [
                {
                  protocol = "tcp";
                  from = 443;
                  to = 443;
                }
                {
                  protocol = "udp";
                  from = 60000;
                  to = 61000;
                }
              ];
            };
            own = compose { };
            serial = "console=ttyAMA0,115200";
          in
          assert
            host.networking.firewall.allowedTCPPortRanges == [
              {
                from = 443;
                to = 443;
              }
            ];
          assert lib.elem {
            from = 60000;
            to = 61000;
          } host.networking.firewall.allowedUDPPortRanges;
          assert lib.elem serial host.boot.kernelParams == hostPlatform.isAarch64;
          assert !lib.elem serial own.boot.kernelParams;
          assert !lib.elem serial base.config.boot.kernelParams;
          assert own.networking.firewall.allowedTCPPortRanges == [ ];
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
