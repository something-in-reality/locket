# The checks `nix flake check` builds, the build gate: the package, clippy and the workspace's
# tests, through crane, the formatting, and the evaluations of the modules and of the systems they
# compose.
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

      # The configuration build renders of the fixture's host `name`.
      rendered = name: lib.importTOML ../crates/build/tests/configuration/${name}.toml;

      # The system of `configuration` over declaration's fixture locket, with this flake's nixpkgs
      # and nix-darwin as the locket's, as lib.outputs composes it: a darwin host reads its guests'
      # devices of `fixture`.
      compose =
        configuration:
        self.lib.compose {
          inherit configuration;
          infrastructure = ../crates/declaration/tests/fixture;
          inputs = { inherit (inputs) nixpkgs nix-darwin; };
          systems = fixture;
        };

      # The fixture's hosts, each on the platform its configuration states, by name.
      fixture = lib.genAttrs [ "dev-3" "dev-5" "laptop" "local-server" ] (name: compose (rendered name));

      # The fixture's host `name` on this platform.
      here = name: compose (rendered name // { platform = system; });

      # The base system of this platform, as the checks compose it.
      base = here "base";

      # Secrets read on the fixture's guest: by the service `relay` `relay-key` of its module
      # `dev-3`'s part `relay`, sealed, and `admin-password`, derived; by `api` `api-token` of its
      # module `shell`'s part `zsh`, sealed, and `admin-password`; and by its users `api-token` and
      # their own `git-credentials`, linked at their git credentials.
      readers = {
        systemd.services.relay.secrets = {
          relay-key = "sealed";
          admin-password = "derived";
        };
        systemd.services.api.secrets = {
          api-token = "sealed";
          admin-password = "derived";
        };
        locket.secrets = {
          git-credentials.path = ".config/git/credentials";
          api-token = true;
        };
      };

      # What lib.locket evaluates of crates/build/tests/locket, whose module `zones` states a
      # record of the locket's own, as the locket's `[locket] modules`.
      locket = self.lib.locket {
        configuration.modules = [ "modules/zones/placeholder.nix" ];
        infrastructure = ../crates/build/tests/locket;
        inputs = { inherit (inputs) nixpkgs; };
      };

      # What the fixture's guest `dev-3`, with `readers` and a mail service's name, records and
      # DKIM key, and its Mac `laptop` compose, and what `locket` evaluates, as the Rust that
      # reads each file parses it: each host's `requirements.json`, build::Requirements; its
      # `configuration.json`, build::SystemConfiguration, less its inputs' revisions and its
      # sources' store paths; its `process.toml`, protocol::process::Process; and the locket's
      # `records.json`, provision::dns::Records.
      composed =
        let
          systems = {
            dev-3 = fixture.dev-3.extendModules {
              modules = [
                readers
                {
                  systemd.services.mail.secrets.dkim = "ed25519";
                  locket.names = [ "mail.example.com" ];
                  locket.dns."example.com" = [
                    {
                      type = "MX";
                      content = "mail.example.com";
                      priority = 10;
                    }
                    {
                      type = "TXT";
                      name = "mail._domainkey";
                      dkim = "dkim";
                    }
                  ];
                }
              ];
            };
            inherit (fixture) laptop;
          };
          json = pkgs.formats.json { };
          toml = pkgs.formats.toml { };
          files =
            name:
            let
              inherit (systems.${name}) config;
              # Its store paths, blanked below, are no references of the files.
              system = builtins.fromJSON (
                builtins.unsafeDiscardStringContext (builtins.readFile config.system.build.configuration)
              );
              blank = lib.mapAttrs (_: _: "");
            in
            pkgs.linkFarm name {
              "requirements.json" = json.generate "requirements.json" config.locket.requirements;
              "configuration.json" = json.generate "configuration.json" (
                system
                // {
                  inputs = blank system.inputs;
                  sources = blank system.sources;
                }
              );
              "process.toml" = toml.generate "process.toml" config.locket.process;
            };
        in
        pkgs.linkFarm "composed" (
          lib.mapAttrs (name: _: files name) systems
          // {
            locket = pkgs.linkFarm "locket" {
              "records.json" = json.generate "records.json" locket.config.dns;
            };
          }
        );
    in
    {
      checks = {
        inherit (config.packages) locket;
        # Clippy on every target, its warnings denied.
        clippy = craneLib.cargoClippy (
          args
          // {
            env = args.env // workspace.componentEnv;
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );
        # Every test of the workspace, the compile-fail tests among them, then its doctests, which
        # reuse the libraries the tests built.
        tests = craneLib.cargoNextest (
          args
          // {
            env = args.env // workspace.componentEnv;
            cargoNextestExtraArgs = "--no-tests=pass --ignore-default-filter --no-fail-fast";
            postCheck = "cargoWithProfile test --locked --doc";
            nativeBuildInputs = args.nativeBuildInputs ++ tools;
          }
        );
      }
      // lib.optionalAttrs hostPlatform.isLinux {
        # The base system of this platform, composed over declaration's fixture from the
        # configuration build renders of it, with this flake's nixpkgs as the locket's.
        base = base.config.system.build.toplevel;
        # The configuration is read-only: a module that sets any of it, a role, a user, a file,
        # fails to evaluate, and the base system evaluates without one; a module sets the secrets
        # the host's users read. What the fixture's hosts compose is the committed
        # crates/build/tests/composed, which `passthru.composed` builds: copying it there rewrites
        # them.
        configuration =
          let
            evaluates =
              module:
              (builtins.tryEval (
                builtins.deepSeq (base.extendModules { modules = [ module ]; }).config.locket true
              )).success;
          in
          assert evaluates { };
          assert evaluates { locket.secrets = { }; };
          assert !evaluates { locket.process.roles = [ "log" ]; };
          assert !evaluates { locket.users = [ "mallory" ]; };
          assert !evaluates { locket.files = [ ]; };
          assert !evaluates { locket.membership.name = "other"; };
          pkgs.runCommand "configuration" { passthru = { inherit composed; }; } ''
            diff --recursive --unified ${../crates/build/tests/composed} ${composed}
            touch $out
          '';
        # A guest's shares, on declaration's fixture guest: each mounts at its path below its
        # user's home, and the directory above the nested one is that user's. The guest imports the
        # hypervisor's module: it serves the home of the first user it shares with its hypervisor
        # on loopback, as the share named for the guest, and its vsock socket runs locket's
        # sshd; the base system imports none of it. The guest's own module gives it devices, one
        # display, `locket.displays`, and sound, `locket.sound`, which its hypervisor's system
        # reads into the guest's file; the base system has neither, and a host that is not a
        # guest is refused each, by name.
        shares =
          let
            guest = (here "dev-3").config;
            parents = guest.systemd.tmpfiles.settings."10-locket-shares";
            samba = guest.services.samba.settings;
            ssh = guest.systemd.services."hypervisor-ssh@".serviceConfig;
            # The messages of the assertions that fail on dev-5, a machine of its own, given `value`
            # of `device`.
            refused =
              device: value:
              map (assertion: assertion.message) (
                lib.filter (assertion: !assertion.assertion)
                  (fixture.dev-5.extendModules { modules = [ { locket.${device} = value; } ]; }).config.assertions
              );
            hypervised = lib.head fixture.laptop.config.locket.guests;
          in
          assert guest.fileSystems."/home/dyl/.config/locket".fsType == "virtiofs";
          assert guest.fileSystems ? "/home/dyl/code";
          assert lib.attrNames parents == [ "/home/dyl/.config" ];
          assert parents."/home/dyl/.config".d.user == "dyl";
          assert parents."/home/dyl/.config".d.group == "users";
          assert guest.hypervisor.home == "dyl";
          assert samba.dev-3.path == "/home/dyl";
          assert samba.global.interfaces == "127.0.0.1";
          assert !lib.elem 445 guest.networking.firewall.allowedTCPPorts;
          assert lib.hasSuffix "/bin/locket sshd" ssh.ExecStart;
          assert ssh.StateDirectory == "locket";
          assert !base.config.services.samba.enable;
          assert !(base.options ? hypervisor);
          assert guest.locket.displays == 1 && guest.locket.sound;
          assert hypervised.displays == 1 && hypervised.sound;
          assert base.config.locket.displays == 0 && !base.config.locket.sound;
          assert
            refused "displays" 1 == [
              "host `dev-5` sets `locket.displays` to 1 and is no guest\nhelp: remove it, only a guest has displays"
            ];
          assert
            refused "sound" true == [
              "host `dev-5` sets `locket.sound` to true and is no guest\nhelp: remove it, only a guest has sound"
            ];
          pkgs.emptyFile;
        # A host's secrets, on declaration's fixture guest, whose configuration holds the secrets
        # it may read rekeyed for it: `relay-key` of its module `dev-3`'s part `relay` and
        # `api-token` of its module `shell`'s part `zsh`, and its user `dyl`'s own
        # `git-credentials` beside those two, which it reads as `readers` states. The guest's
        # system holds those it reads alone. The daemon's unit names none
        # of them and waits for no network; locket-secrets.service opens them, on a ramfs, before
        # each user's hjem activation; a service that reads one starts after it, takes it as its
        # credential, and restarts when a sealed one changes, and on no other's change. A sealed
        # name without a file, a derived name with one, a name of two kinds or of a user, a path
        # that breaks its grammar, and a path a home file or another secret claims each fail; a
        # user's name without a file gives the user nothing.
        secrets =
          let
            configuration = rendered "dev-3" // {
              platform = system;
            };
            extended = configuration: modules: (compose configuration).extendModules { inherit modules; };
            guest = (extended configuration [ readers ]).config;
            inherit (configuration.readable) services;
            opened = guest.locket.process.secrets;
            # The guest with the relay key's sealed bytes replaced by the API token's.
            changed =
              (extended (
                configuration
                // {
                  readable = configuration.readable // {
                    services = services // {
                      relay-key = services.api-token;
                    };
                  };
                }
              ) [ readers ]).config;
            unit = system: name: "${system.systemd.units."${name}.service".unit}";
            same = name: unit guest name == unit changed name;
            locket = guest.systemd.services.locket;
            opener = guest.systemd.services.locket-secrets;
            relay = guest.systemd.services.relay;
            # Whether the guest with `modules` fails to evaluate or to assert.
            fails =
              modules:
              let
                config = (extended configuration modules).config;
                checked = builtins.tryEval (
                  builtins.deepSeq [
                    config.locket.secrets
                    config.locket.process.secrets
                    (map (assertion: assertion.assertion) config.assertions)
                  ] (lib.all (assertion: assertion.assertion) config.assertions)
                );
              in
              !checked.success || !checked.value;
            beside =
              module:
              fails [
                readers
                module
              ];
          in
          assert
            lib.attrNames opened.services == [
              "admin-password"
              "api-token"
              "relay-key"
            ];
          assert opened.services.admin-password == "derived";
          assert opened.services.relay-key ? sealed;
          assert
            lib.mapAttrs (_: lib.attrNames) opened.users == {
              dyl = [
                "api-token"
                "git-credentials"
              ];
            };
          assert
            (extended configuration [ ]).config.locket.process.secrets == {
              services = { };
              users.dyl = { };
            };
          assert
            toString guest.hjem.users.dyl.files.".config/git/credentials".source
            == "/run/locket/dyl/git-credentials";
          assert !(guest.users.groups ? locket);
          assert guest.systemd.services ? "hjem-activate@";
          assert locket.serviceConfig.Type == "notify";
          assert !locket.stopIfChanged;
          assert !lib.hasInfix "--secrets" locket.serviceConfig.ExecStart;
          assert !lib.elem "locket-secrets.service" (locket.after ++ locket.wants);
          assert !lib.elem "network-online.target" (locket.after ++ locket.wants);
          assert opener.serviceConfig.Type == "oneshot";
          assert opener.serviceConfig.RemainAfterExit;
          assert !opener.stopIfChanged;
          assert lib.elem "hjem-activate@dyl.service" opener.before;
          assert lib.elem "multi-user.target" opener.wantedBy;
          assert lib.elem "locket-credential.service" opener.wants;
          assert lib.elem "locket-credential.service" opener.after;
          assert opener.serviceConfig.LoadCredential == "locket:/boot/locket";
          assert opener.serviceConfig.PrivateNetwork;
          assert opener.serviceConfig.ProtectSystem == "strict";
          assert lib.hasInfix ''/bin/locket" "secrets" "--config" "/nix/store/''
            opener.serviceConfig.ExecStart;
          assert opener.unitConfig.RequiresMountsFor == [ "/run/locket.d" ];
          assert lib.any (
            mount: mount.where == "/run/locket.d" && mount.type == "ramfs"
          ) guest.systemd.mounts;
          assert lib.elem "locket-secrets.service" (relay.after ++ relay.wants);
          assert relay.restartTriggers == [ services.relay-key.sealed ];
          assert
            relay.serviceConfig.LoadCredential == [
              "admin-password:/run/locket/admin-password"
              "relay-key:/run/locket/relay-key"
            ];
          assert !lib.elem "locket-secrets.service" guest.systemd.services.sshd.after;
          assert !same "relay";
          assert !same "locket-secrets";
          assert same "api";
          assert same "locket";
          assert !fails [ readers ];
          assert !beside { locket.secrets.other = true; };
          assert beside { systemd.services.relay.secrets.other = "sealed"; };
          assert fails [ { systemd.services.web.secrets.relay-key = "derived"; } ];
          assert beside { systemd.services.web.secrets.relay-key = "derived"; };
          assert beside { systemd.services.web.secrets.dyl = "derived"; };
          assert beside { systemd.services.web.secrets.other = "opened"; };
          assert beside { locket.secrets.relay-key = false; };
          assert beside { locket.secrets.relay-key.path = ""; };
          assert beside { locket.secrets.relay-key.path = "/etc/netrc"; };
          assert beside { locket.secrets.relay-key.path = ".config/../netrc"; };
          assert beside { locket.secrets.relay-key.path = ".zshrc"; };
          assert beside {
            locket.secrets = {
              relay-key.path = ".netrc";
              api-token.path = ".netrc";
            };
          };
          assert fails [
            { locket.secrets.relay-key.path = ".netrc"; }
            { locket.secrets.relay-key.path = ".config/netrc"; }
          ];
          pkgs.emptyFile;
        # A NixOS host's firewall admits its endpoint's UDP port, and what its modules open, here
        # the fixture's openssh its port 22; its cloud firewall rule, derived from it, admits the
        # same. On Arm every host, the base system among them, has the PL011 serial port
        # `ttyAMA0` as a console, as Compute Engine's is. The gateway's host, `edge`, opens 80,
        # 443 and each listener's port, answers to each app domain and listener name, and its
        # process holds every host's listeners, as a listener's host's holds its own; a plain
        # listener on 443 and a listener's name that is an app's domain are refused on the
        # gateway, and a listener in a locket with no gateway on its host.
        cloud =
          let
            own = (here "dev-5").config;
            serial = "console=ttyAMA0,115200";
            # `dev-5` stating `listeners`, beside `edge` when `gateway`, as one locket's systems.
            ingress =
              listeners: gateway:
              let
                on =
                  configuration:
                  self.lib.compose {
                    inherit configuration;
                    infrastructure = ../crates/declaration/tests/fixture;
                    inputs = { inherit (inputs) nixpkgs nix-darwin; };
                    systems = locket;
                  };
                dev-5 = rendered "dev-5" // {
                  platform = system;
                };
                locket = {
                  dev-5 = (on dev-5).extendModules { modules = [ { locket.listeners = listeners; } ]; };
                }
                // lib.optionalAttrs gateway {
                  edge = on (
                    dev-5
                    // {
                      name = "edge";
                      process = dev-5.process // {
                        gateway = {
                          hosts = { };
                          routes."example.org" = {
                            app = "site";
                            hosts = [ "dev-5" ];
                          };
                        };
                      };
                    }
                  );
                };
              in
              locket;
            # The messages of the gateway's assertions `system` fails.
            refusals =
              system:
              map (assertion: assertion.message) (
                lib.filter (
                  assertion:
                  !assertion.assertion
                  && lib.any (prefix: lib.hasPrefix prefix assertion.message) [
                    "port "
                    "duplicate port "
                    "listener name "
                    "missing role "
                  ]
                ) system.config.assertions
              );
            mail = [
              {
                name = "mail.example.org";
                port = 25;
                local = 10025;
              }
              {
                name = "mail.example.org";
                port = 993;
                local = 10993;
                implicit-tls = true;
              }
            ];
            served = ingress mail true;
            edge = served.edge.config;
            refused =
              listener: gateway:
              refusals (ingress (mail ++ [ listener ]) gateway).${if gateway then "edge" else "dev-5"};
          in
          assert lib.all (port: lib.elem port edge.networking.firewall.allowedTCPPorts) [
            25
            80
            443
            993
          ];
          assert
            edge.locket.names == [
              "example.org"
              "mail.example.org"
            ];
          assert
            map (listener: listener.port) edge.locket.process.gateway.listeners.dev-5 == [
              25
              993
            ];
          assert
            map (listener: listener.local) served.dev-5.config.locket.process.listeners == [
              10025
              10993
            ];
          assert !(edge.locket.process ? listeners);
          assert refusals served.edge == [ ] && refusals served.dev-5 == [ ];
          assert
            refused {
              name = "web.example.org";
              port = 443;
              local = 10443;
            } true == [
              "port 443 claimed by the gateway's apps and listener `web.example.org` of host `dev-5`\nhelp: set `implicit-tls` and a name of its own on each service sharing a port"
            ];
          assert
            refused {
              name = "example.org";
              port = 993;
              local = 11993;
              implicit-tls = true;
            } true == [
              "listener name `example.org` is the domain of app `site`\nhelp: name the listener apart from the app's domain"
            ];
          assert lib.length (refusals (ingress mail false).dev-5) == 2;
          assert own.networking.firewall.allowedUDPPorts == [ 23566 ];
          assert own.networking.firewall.allowedTCPPorts == [ 22 ];
          assert
            own.locket.requirements.accounts.ports == [
              "22/tcp"
              "23566/udp"
            ];
          assert base.config.networking.firewall.allowedUDPPorts == [ 23566 ];
          assert lib.elem serial own.boot.kernelParams == hostPlatform.isAarch64;
          assert lib.elem serial base.config.boot.kernelParams == hostPlatform.isAarch64;
          pkgs.emptyFile;
        # What a NixOS host requires of the accounts, its modules' options and the ports its
        # firewall admits, as locket.requirements holds it for build::Requirements. A DKIM record
        # names a signing key a service reads, which the host derives; a record that names
        # another secret fails. A Resend domain's key is a sealed secret the host may read;
        # another fails.
        requirements =
          let
            required =
              (compose (
                rendered "dev-5"
                // {
                  platform = system;
                  readable = {
                    services.resend-key = {
                      sealed = "";
                      associated-data = [
                        "modules/mail/stalwart/secrets/resend-key.secret"
                        "resend-key"
                      ];
                    };
                    users = { };
                  };
                }
              )).extendModules
                {
                  modules = [
                    {
                      locket.names = [ "mail.example.com" ];
                      locket.dns."example.com" = [
                        {
                          type = "MX";
                          content = "mail.example.com";
                          priority = 10;
                        }
                        {
                          type = "TXT";
                          name = "mail._domainkey";
                          dkim = "dkim";
                        }
                      ];
                      systemd.services.mail.secrets.dkim = "ed25519";
                      locket.resend."example.com" = {
                        region = "ap-northeast-1";
                        key = "resend-key";
                      };
                      networking.firewall.allowedTCPPorts = [ 25 ];
                      networking.firewall.allowedUDPPortRanges = [
                        {
                          from = 60000;
                          to = 61000;
                        }
                      ];
                    }
                  ];
                };
            accounts = required.config.locket.requirements.accounts;
            record = lib.head accounts.dns."example.com";
            fails =
              dns:
              let
                extended = required.extendModules { modules = [ { locket.dns."example.com" = dns; } ]; };
              in
              !(builtins.tryEval (builtins.deepSeq extended.config.locket.requirements.accounts.dns true))
              .success;
          in
          assert accounts.names == [ "mail.example.com" ];
          assert lib.elem "25/tcp" accounts.ports;
          assert lib.elem "60000-61000/udp" accounts.ports;
          assert record.name == null && record.priority == 10;
          assert accounts.resend."example.com".key == "resend-key";
          assert
            !(builtins.tryEval (
              builtins.deepSeq
                (required.extendModules {
                  modules = [ { locket.resend."example.com".key = lib.mkForce "other-key"; } ];
                }).config.locket.requirements.accounts.resend
                true
            )).success;
          assert (lib.last accounts.dns."example.com").dkim == "dkim";
          assert required.config.locket.process.secrets.services.dkim == "ed25519";
          assert fails [
            {
              type = "TXT";
              dkim = "other";
            }
          ];
          assert required.config.locket.requirements.secrets.named == [ ];
          pkgs.emptyFile;
        # A NixOS host's system installs its membership, which this check builds, at
        # /etc/locket/membership.toml; the base system belongs to no locket and installs none.
        membership =
          let
            host = (here "dev-5").config;
          in
          assert !(base.config.environment.etc ? "locket/membership.toml");
          host.environment.etc."locket/membership.toml".source;
      }
      // lib.optionalAttrs hostPlatform.isDarwin {
        # The darwin host of declaration's fixture locket on this platform, composed from the
        # configuration build renders of it, with this flake's nixpkgs and nix-darwin as the
        # locket's; its system installs its membership at /etc/locket/membership.toml, runs its
        # process as its primary user, the launcher's child `locket daemon laptop --config`,
        # logging to that user's ~/Library/Logs, and lets that user run the switch's commands as
        # root without a password.
        darwin =
          let
            host = (here "laptop").config;
            daemon = host.launchd.daemons.locket.serviceConfig;
            command = lib.last daemon.ProgramArguments;
            rule = ''dyl ALL = (root) NOPASSWD: /nix/store/*/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set /nix/store/*, /nix/store/*/activate ""'';
          in
          assert host.environment.etc."locket/membership.toml".enable;
          assert !(host.locket.requirements ? accounts);
          assert daemon.Label == "org.nixos.locket";
          assert daemon.UserName == "dyl";
          assert lib.hasInfix "-locket-launcher/bin/Locket /nix/store/" command;
          assert lib.hasInfix "/bin/locket daemon laptop --config /nix/store/" command;
          assert daemon.StandardErrorPath == "/Users/dyl/Library/Logs/locket.log";
          assert lib.elem rule (lib.splitString "\n" host.security.sudo.extraConfig);
          assert lib.hasInfix "/usr/sbin/visudo -c" host.system.checks.text;
          host.system.build.toplevel;
      };
    };
}
