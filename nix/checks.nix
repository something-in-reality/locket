# The flake's checks, each a rule that crosses two modules, or a module and the locket's files:
#
# - `evaluation`: lib.outputs over the fixture locket in checks/fixture/ and the fixture chain in
#   checks/chain/. Each host is a configuration of its platform's class by its name, or by its
#   locket and its name where a chain states the name twice; its system evaluates to its toplevel's
#   derivation; its roles, its users and its locket's name reach its configuration; its `modules`
#   names a part, or each part of a module, a directory or a file; the flake's `locket` is each
#   locket's file as nix reads it and each host as it evaluates, as fixture/locket.json states
#   them, a hostname's records from each module that states them, the edge's vendor's firewall
#   admitting HTTP, HTTPS, each port of every host's hostnames and the endpoint's UDP port, and no
#   other host's; each host's system in it is its toplevel's store path and derivation; the edge's
#   own firewall admits HTTP, HTTPS and those ports, and no other host's does; each NixOS host's
#   firewall admits its endpoint's UDP port; a hostname two modules serve is refused; on Linux, the
#   base image evaluates.
# - `modules`: the modules of a locket's host over the fixture. Each host's system installs its
#   membership: its locket's name, its own and its locket's relay. Each host's users are its
#   accounts; each part's home is placed in each user's home and each user's in their own; a NixOS
#   host keeps each path its modules state, a unit's state directory among them, its own state and
#   the kernel's as cache; hjem places none of a user's sealed files; a unit that reads a sealed
#   file loads it as a credential, and starts once it is written and restarts each time it changes
#   where multi-user.target wants it, and is restarted only while it runs otherwise; a switch is
#   refused where the persistent root holds data no kept path holds; on a Mac a daemon that reads a
#   sealed file is started or restarted each time it is written.
#
# Each holds once it evaluates, and builds nothing but an empty file. The fixtures are read from the
# flake's source, so each of their files is one git tracks.
{ self, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      self',
      ...
    }:
    let
      # The base image's system, on a Linux platform.
      base = self'.packages.image.passthru.base.config;

      fixture = self.lib.outputs { self = ./checks/fixture; };
      chain = self.lib.outputs { self = ./checks/chain; };

      exeter = fixture.nixosConfigurations.exeter.config;
      arm = fixture.nixosConfigurations.arm.config;
      mac = fixture.darwinConfigurations.mac.config;
      one = chain.nixosConfigurations."one/exeter".config;
      two = chain.nixosConfigurations."two/exeter".config;

      # Whether `path` is the derivation of a system named by `pattern`.
      system = pattern: path: builtins.match "/nix/store/[0-9a-z]{32}-${pattern}\\.drv" path != null;

      # The TCP ports the edge admits for the fixture, in order.
      forwarded = [
        25
        80
        443
        8443
      ];

      # The flake's `locket` less each host's system, which nix's version decides, and with each
      # hostname's records in order of their values, as modules merge them in any order.
      normal =
        evaluated:
        evaluated
        // {
          hosts = lib.mapAttrs (
            _:
            lib.mapAttrs (
              _: host:
              removeAttrs host [ "system" ]
              // {
                hostnames = lib.mapAttrs (
                  _: hostname: hostname // { records = lib.sort (a: b: a.value < b.value) hostname.records; }
                ) host.hostnames;
              }
            )
          ) evaluated.hosts;
        };

      # The check that holds where each of `holds` does, and otherwise names each that does not.
      verdict =
        holds:
        let
          failed = lib.filter (check: !check.held) holds;
        in
        if failed == [ ] then
          pkgs.emptyFile
        else
          throw (
            lib.concatMapStringsSep "\n" (check: "not held: ${check.rule}: ${builtins.toJSON check.got}") failed
          );

      evaluation = [
        {
          rule = "each host is a configuration of its platform's class, by its name";
          held =
            lib.attrNames fixture.nixosConfigurations == [
              "arm"
              "exeter"
            ]
            && lib.attrNames fixture.darwinConfigurations == [ "mac" ];
          got = {
            nixos = lib.attrNames fixture.nixosConfigurations;
            darwin = lib.attrNames fixture.darwinConfigurations;
          };
        }
        {
          rule = "a chain's host is named by its locket and its name where two lockets state the name";
          held =
            lib.attrNames chain.nixosConfigurations == [
              "one/exeter"
              "two/exeter"
              "york"
            ];
          got = lib.attrNames chain.nixosConfigurations;
        }
        {
          rule = "a host's system evaluates to its toplevel's derivation";
          held =
            system "nixos-system-exeter-.+" exeter.system.build.toplevel.drvPath
            && system "nixos-system-arm-.+" arm.system.build.toplevel.drvPath
            && system "darwin-system-.+" mac.system.build.toplevel.drvPath;
          got = map (config: config.system.build.toplevel.drvPath) [
            exeter
            arm
            mac
          ];
        }
        {
          rule = "a host's roles and users reach its configuration";
          held =
            exeter.locket.roles == [
              "log"
              "object"
              "edge"
            ]
            && arm.locket.roles == [ "builder" ]
            && mac.locket.roles == [ ]
            && exeter.locket.users == [ "alice" ]
            && arm.locket.users == [ ];
          got = map (config: { inherit (config.locket) roles users; }) [
            exeter
            arm
            mac
          ];
        }
        {
          rule = "a host's locket's name reaches its configuration: its file's `[locket] name`, or a chain's file's stem";
          held =
            exeter.locket.name == "fixture"
            && mac.locket.name == "fixture"
            && one.locket.name == "one"
            && two.locket.name == "two";
          got = map (config: config.locket.name) [
            exeter
            mac
            one
            two
          ];
        }
        {
          rule = "a host's `modules` names a part, or every part of a module, a directory or a file";
          held = lib.all (name: exeter.locket.hostnames ? ${name}) [
            "mail.example.org"
            "_dmarc.example.org"
          ];
          got = lib.attrNames exeter.locket.hostnames;
        }
        {
          rule = "the flake's `locket` is each locket's file as nix reads it and each host as it evaluates: its configuration's name, its platform, its hostnames with their ports and each module's records, the sealed files it reads, and the ports its vendor's firewall admits, as fixture/locket.json states them";
          held = normal fixture.locket == normal (lib.importJSON ./checks/fixture/locket.json);
          got = normal fixture.locket;
        }
        {
          rule = "each host's system in the flake's `locket` is its toplevel's store path and derivation";
          held =
            lib.all
              (
                host:
                let
                  evaluated = fixture.locket.hosts.fixture.${host}.system;
                  toplevel =
                    fixture.${
                      if host == "mac" then "darwinConfigurations" else "nixosConfigurations"
                    }.${host}.config.system.build.toplevel;
                in
                evaluated.path == toplevel.outPath && evaluated.derivation == toplevel.drvPath
              )
              [
                "exeter"
                "arm"
                "mac"
              ];
          got = lib.mapAttrs (_: host: host.system) fixture.locket.hosts.fixture;
        }
        {
          rule = "the edge admits HTTP, HTTPS and each port of every host's hostnames, and no other host admits them; each NixOS host admits its endpoint's UDP port";
          held =
            lib.all (port: lib.elem port exeter.networking.firewall.allowedTCPPorts) forwarded
            && !lib.any (port: lib.elem port arm.networking.firewall.allowedTCPPorts) forwarded
            && lib.all (config: lib.elem config.locket.port config.networking.firewall.allowedUDPPorts) [
              exeter
              arm
            ];
          got = {
            exeter = { inherit (exeter.networking.firewall) allowedTCPPorts allowedUDPPorts; };
            arm = { inherit (arm.networking.firewall) allowedTCPPorts allowedUDPPorts; };
          };
        }
        {
          rule = "a hostname two modules serve on ports is refused";
          held =
            let
              hostnames = chain.nixosConfigurations."two/exeter".config.locket.hostnames;
            in
            !(builtins.tryEval (builtins.deepSeq hostnames hostnames)).success;
          got = null;
        }
      ]
      ++ lib.optional pkgs.stdenv.hostPlatform.isLinux {
        rule = "the base image evaluates to a system";
        held = system "nixos-system-.+" base.system.build.toplevel.drvPath;
        got = base.system.build.toplevel.drvPath;
      };

      reader = exeter.systemd.services.mail;
      restart = exeter.systemd.paths.locket-secrets-mail.pathConfig;
      tried = exeter.systemd.paths.locket-secrets-backup.pathConfig;

      # The sources of each file hjem places for alice that lie in the directory of sealed files.
      hjemSecrets =
        config:
        lib.filter (lib.hasPrefix "/run/secrets") (
          map (file: toString (file.source or "")) (lib.attrValues config.hjem.users.alice.files)
        );

      # The restart of the Mac's daemon `sync`.
      kickstart = mac.launchd.daemons.locket-secrets-sync;

      modules = [
        {
          rule = "a host's system installs its membership at /etc/locket/membership.toml: its locket's name, its own, and its locket's relay where the locket states one";
          held =
            exeter.locket.membership == {
              locket = "fixture";
              host = "exeter";
            }
            &&
              mac.locket.membership == {
                locket = "fixture";
                host = "mac";
              }
            &&
              one.locket.membership == {
                locket = "one";
                host = "exeter";
                relay = "relay.example.org";
              }
            &&
              lib.all
                (
                  system:
                  system.config.environment.etc."locket/membership.toml".source
                  == (system.pkgs.formats.toml { }).generate "membership.toml" system.config.locket.membership
                )
                [
                  fixture.nixosConfigurations.exeter
                  fixture.darwinConfigurations.mac
                  chain.nixosConfigurations."one/exeter"
                ];
          got = map (config: config.locket.membership) [
            exeter
            mac
            one
          ];
        }
        {
          rule = "a host's users are its accounts, a Mac's with their homes below /Users";
          held = exeter.users.users.alice.isNormalUser && mac.users.users.alice.home == "/Users/alice";
          got = {
            nixos = exeter.users.users.alice.isNormalUser;
            darwin = mac.users.users.alice.home;
          };
        }
        {
          rule = "each part's home is placed in the home of each of the host's users, and each user's in their own";
          held =
            lib.all
              (
                config:
                builtins.readFile config.hjem.users.alice.files.".config/base".source == "base\n"
                && builtins.readFile config.hjem.users.alice.files.".gitconfig".source == "[user]\n\tname = alice\n"
              )
              [
                exeter
                mac
              ];
          got = map (config: lib.attrNames config.hjem.users.alice.files) [
            exeter
            mac
          ];
        }
        {
          rule = "a NixOS host keeps each path stated, a unit's state directory among them, once";
          held =
            lib.all (path: lib.elem path exeter.locket.persistence.kept) [
              "/var/lib/mail"
              "/var/lib/locket"
              "/var/log"
              "/home/alice/notes"
            ]
            && !lib.elem "/home/alice/notes/drafts" exeter.locket.persistence.kept;
          got = exeter.locket.persistence.kept;
        }
        {
          rule = "the host's own state and the kernel's are cache";
          held = lib.all (path: lib.elem path exeter.locket.persistence.cache) [
            "/var/lib/nixos"
            "/var/lib/systemd"
            "/var/log"
            "/var/lib/locket"
          ];
          got = exeter.locket.persistence.cache;
        }
        {
          rule = "a host with users keeps hjem's manifest as its own state, cache";
          held =
            lib.elem "/var/lib/hjem" exeter.locket.persistence.kept
            && lib.elem "/var/lib/hjem" exeter.locket.persistence.cache
            && !lib.elem "/var/lib/hjem" arm.locket.persistence.kept;
          got = {
            exeter = exeter.locket.persistence.kept;
            arm = arm.locket.persistence.kept;
          };
        }
        {
          rule = "hjem places no file of the directory of sealed files";
          held = lib.all (config: hjemSecrets config == [ ]) [
            exeter
            mac
          ];
          got = map hjemSecrets [
            exeter
            mac
          ];
        }
        {
          rule = "a unit that reads a sealed file loads it as a credential, and starts once it is written and restarts each time it changes where multi-user.target wants it";
          held =
            reader.serviceConfig.LoadCredential == [ "resend-key:/run/secrets/resend-key" ]
            && reader.unitConfig.ConditionPathExists == [ "/run/secrets/resend-key" ]
            && restart.PathChanged == [ "/run/secrets/resend-key" ]
            && restart.Unit == "locket-restart@mail.service"
            &&
              lib.hasSuffix "systemctl restart %i.service"
                exeter.systemd.services."locket-restart@".serviceConfig.ExecStart;
          got = {
            inherit (reader) serviceConfig unitConfig;
            inherit restart;
          };
        }
        {
          rule = "a unit nothing starts at boot that reads a sealed file is restarted only while it runs, so a write never runs a oneshot";
          held =
            tried.PathChanged == [ "/run/secrets/backup-key" ]
            && tried.Unit == "locket-try-restart@backup.service"
            &&
              lib.hasSuffix "systemctl try-restart %i.service"
                exeter.systemd.services."locket-try-restart@".serviceConfig.ExecStart;
          got = tried;
        }
        {
          rule = "a NixOS host refuses a switch to a system whose persistent root holds data it does not keep";
          held =
            exeter.system.preSwitchChecks ? locket-persistence
            && lib.hasInfix "/var/lib/mail" exeter.system.preSwitchChecks.locket-persistence;
          got = exeter.system.preSwitchChecks;
        }
        {
          rule = "on a Mac a daemon that reads a sealed file is started or restarted each time it is written";
          held =
            kickstart.serviceConfig.WatchPaths == [ "/run/secrets/sync-key" ]
            && !kickstart.serviceConfig.RunAtLoad
            && kickstart.command == "/bin/launchctl kickstart -k system/org.nixos.sync";
          got = {
            inherit (kickstart) command;
            inherit (kickstart.serviceConfig) WatchPaths RunAtLoad;
          };
        }
      ];
    in
    {
      checks.evaluation = verdict evaluation;
      checks.modules = verdict modules;
    };
}
