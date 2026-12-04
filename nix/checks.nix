# The checks `nix flake check` builds, the build gate: clippy and the workspace's tests, through
# crane, the dependency graph's bans, the formatting, the evaluations of the core's modules over
# declaration's fixture, and each module's own, `modules/<module>/nix/checks.nix`, a function of
# `{ self, inputs, lib, pkgs }` to checks by name.
{ inputs, self, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      workspace,
      ...
    }:
    let
      inherit (workspace) craneLib commonArgs args;

      # The programs the tests run, and the certificate roots a TLS client reads as it is built:
      # Compute's SDK refuses to build its client where the machine has none, as in the sandbox.
      tools = [
        pkgs.nix
        pkgs.procps
        pkgs.cacert
      ];

      # The workspace's source without `modules/` and without each line of a manifest marked
      # `# module`: the core alone, every module's crate and feature gone.
      core = pkgs.runCommand "locket-core-source" { } ''
        cp -r ${args.src} $out
        chmod -R u+w $out
        rm -r $out/modules
        sed -i '/# module$/d' $out/Cargo.toml $out/bin/locket/Cargo.toml
      '';

      # The configuration build renders of the fixture's host `name` (BLESS=1 writes them).
      rendered = name: lib.importTOML ../core/build/tests/configuration/${name}.toml;

      # The system of `configuration` over declaration's fixture, with this flake's nixpkgs and
      # nix-darwin as the locket's and build's test module `edge` as locket's modules, as
      # lib.outputs composes it.
      compose =
        configuration:
        self.lib.compose {
          inherit configuration;
          infrastructure = ../core/declaration/tests/fixture;
          inputs = { inherit (inputs) nixpkgs nix-darwin; };
          systems = fixture;
          modules = self.lib.modules ../core/build/tests/modules;
        };

      # The fixture's hosts, each on its own platform, by name.
      fixture = lib.genAttrs [ "dev-3" "dev-5" "laptop" "local-server" ] (name: compose (rendered name));

      # The base system of this platform.
      base = compose (rendered "base" // { inherit system; });

      # Each module's own checks.
      modules =
        let
          entries = if builtins.pathExists ../modules then builtins.readDir ../modules else { };
          checks = module: ../modules/${module}/nix/checks.nix;
        in
        lib.concatMapAttrs (
          module: type:
          lib.optionalAttrs (type == "directory" && builtins.pathExists (checks module)) (
            import (checks module) {
              inherit
                self
                inputs
                lib
                pkgs
                ;
            }
          )
        ) entries;

      # What `configuration.json` holds of `composed`, a system, less its inputs' revisions and
      # its sources' store paths: build/tests/composed/<host>/configuration.json, which
      # build::System reads.
      configuration =
        composed:
        let
          read = builtins.fromJSON (
            builtins.unsafeDiscardStringContext (builtins.readFile composed.config.system.build.configuration)
          );
          blank = lib.mapAttrs (_: _: "");
        in
        read
        // {
          inputs = blank read.inputs;
          sources = blank read.sources;
        };
      composed = lib.mapAttrs (_: configuration) fixture;

      # What the locket requires beside its hosts, of the fixture's `[locket] modules`:
      # build/tests/composed/requirements.json, which provider::Requirements reads.
      locket = self.lib.locket {
        configuration = rendered "locket";
        infrastructure = ../core/declaration/tests/fixture;
        inputs = { inherit (inputs) nixpkgs; };
      };

      # The messages of the failed assertions of `composed` with `modules`.
      refused =
        composed: modules:
        map (assertion: assertion.message) (
          lib.filter (assertion: !assertion.assertion)
            (composed.extendModules { inherit modules; }).config.assertions
        );
      # Whether `composed` writes its `configuration.json`, which every failed assertion refuses.
      written =
        composed: (builtins.tryEval (builtins.readFile composed.config.system.build.configuration)).success;
      # Whether `composed` with `module` evaluates its configuration.
      evaluates =
        composed: module:
        (builtins.tryEval (
          builtins.deepSeq (composed.extendModules { modules = [ module ]; }).config.locket.configuration true
        )).success;

      # The check `name` that holds `assertions`, each `[ name holds ]`, and fails evaluating
      # naming the first that fails; `passthru` holds what the fixture's hosts compose.
      holds =
        name: assertions:
        let
          failed = lib.findFirst (assertion: !(lib.elemAt assertion 1)) null assertions;
        in
        pkgs.runCommand name {
          passthru = {
            inherit composed;
            requirements = locket.config.locket.requirements;
          };
        } (if failed == null then "touch $out" else throw "check `${name}` failed: ${lib.head failed}");
    in
    {
      checks = {
        # Clippy on every target, its warnings denied.
        clippy = craneLib.cargoClippy (
          args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
            env = args.env // workspace.templateEnv;
          }
        );
        # The dependency graph deny.toml holds.
        deny = craneLib.cargoDeny (
          commonArgs
          // {
            cargoDenyChecks = "bans";
          }
        );
        # Every test of the workspace, the compile-fail tests among them, then its doctests, which
        # reuse the libraries the tests built.
        tests = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass --ignore-default-filter --no-fail-fast";
            postCheck = "cargoWithProfile test --locked --doc";
            nativeBuildInputs = args.nativeBuildInputs ++ tools;
            env = args.env // workspace.templateEnv;
          }
        );
        # The core alone builds and its tests pass, its lock written again without the modules.
        core = craneLib.cargoNextest (
          args
          // {
            src = core;
            cargoExtraArgs = "";
            cargoNextestExtraArgs = "--no-tests=pass --ignore-default-filter --no-fail-fast";
            postCheck = "cargoWithProfile test --doc";
            nativeBuildInputs = args.nativeBuildInputs ++ tools;
          }
        );
      }
      // lib.optionalAttrs (system == "aarch64-linux") {
        # The base system of this platform, composed with no host.
        base = base.config.system.build.toplevel;

        # The configuration is read-only: a module that sets any of it fails to evaluate. What the
        # fixture's hosts and the locket state is the committed build/tests/composed, which
        # `passthru.composed` and `passthru.requirements` hold.
        configuration =
          let
            committed = name: lib.importJSON ../core/build/tests/composed/${name}/configuration.json;
          in
          (holds "configuration" [
            [
              "evaluates"
              (evaluates base { })
            ]
            [
              "users are read-only"
              (!evaluates fixture.dev-5 { locket.users = [ "mallory" ]; })
            ]
            [
              "membership is read-only"
              (!evaluates fixture.dev-5 { locket.membership.name = "other"; })
            ]
            [
              "composed"
              (
                lib.all (name: committed name == composed.${name}) (lib.attrNames composed)
                &&
                  lib.importJSON ../core/build/tests/composed/requirements.json == locket.config.locket.requirements
              )
            ]
          ]);

        # A unit's service takes its credential as `locket`, placed at /run/locket/units/<unit>,
        # after the opener; a sealed secret without a file and two kinds of one name are refused.
        # `dev-3`, its service `relay` reading a sealed and a derived secret and `dyl` a linked
        # one, opens those alone; `relay` restarts when the sealed one changes alone; the opener
        # runs once before the users' homes are linked, on its ramfs, with no network and a
        # read-only system, and neither the daemon nor sshd waits for it; a link's path is relative
        # of plain components and claimed by no other file.
        secrets =
          let
            web = fixture.dev-5.config;
            builder = fixture.local-server.config;
            readers = {
              systemd.services.relay = {
                script = "exec sleep infinity";
                secrets = {
                  relay-key = "sealed";
                  admin-password = "derived";
                };
              };
              locket.secrets.git-credentials.path = ".config/git/credentials";
            };
            dev-3 = fixture.dev-3.extendModules { modules = [ readers ]; };
            reader = dev-3.config;
            relay = reader.systemd.services.relay;
            opener = reader.systemd.services.locket-secrets;
            daemon = reader.systemd.services.locket;
            # Whether `dev-3` with its readers and `modules` is refused.
            fails = modules: !written (dev-3.extendModules { inherit modules; });
            linked = path: { locket.secrets.git-credentials.path = lib.mkForce path; };
          in
          holds "secrets" [
            [
              "credential"
              (lib.elem "locket:/run/locket/units/web" web.systemd.services.web.serviceConfig.LoadCredential)
            ]
            [
              "opened units"
              (
                web.locket.opened.units == [
                  "builder"
                  "web"
                ]
              )
            ]
            [
              "after the opener"
              (lib.elem "locket-secrets.service" web.systemd.services.web.after)
            ]
            [
              "builder's credential"
              (lib.elem "locket:/run/locket/units/builder" builder.systemd.services.locket-builder.serviceConfig.LoadCredential)
            ]
            [
              "builder trusted"
              (
                lib.elem "locket-builder" builder.nix.settings.trusted-users
                && !lib.elem "locket-builder" fixture.dev-3.config.nix.settings.trusted-users
              )
            ]
            [
              "sealed without a file"
              (!evaluates fixture.dev-5 { systemd.services.web.secrets.missing = "sealed"; })
            ]
            [
              "opened alone"
              (
                lib.attrNames reader.locket.opened.services == [
                  "admin-password"
                  "relay-key"
                ]
                &&
                  lib.mapAttrs (_: lib.attrNames) reader.locket.opened.users == {
                    dyl = [ "git-credentials" ];
                  }
                && fixture.dev-3.config.locket.opened.users == { dyl = { }; }
              )
            ]
            [
              "restart triggers"
              (relay.restartTriggers == [ reader.locket.readable.services.relay-key.sealed ])
            ]
            [
              "loaded"
              (
                relay.serviceConfig.LoadCredential == [
                  "admin-password:/run/locket/admin-password"
                  "relay-key:/run/locket/relay-key"
                ]
                && lib.elem "locket-secrets.service" relay.after
              )
            ]
            [
              "opener ordering"
              (
                opener.serviceConfig.Type == "oneshot"
                && opener.serviceConfig.RemainAfterExit
                && !opener.stopIfChanged
                && lib.elem "multi-user.target" opener.wantedBy
                && lib.elem "hjem-activate@dyl.service" opener.before
                && lib.elem "locket-credential.service" opener.wants
                && lib.elem "locket-credential.service" opener.after
                && opener.unitConfig.RequiresMountsFor == [ "/run/locket.d" ]
                && lib.any (mount: mount.where == "/run/locket.d" && mount.type == "ramfs") reader.systemd.mounts
              )
            ]
            [
              "opener isolation"
              (
                opener.serviceConfig.LoadCredential == "locket:/boot/locket"
                && opener.serviceConfig.PrivateNetwork
                && opener.serviceConfig.ProtectSystem == "strict"
                && opener.serviceConfig.RestrictAddressFamilies == [ "AF_UNIX" ]
                && opener.serviceConfig.NoNewPrivileges
              )
            ]
            [
              "daemon apart"
              (
                !lib.elem "locket-secrets.service" (daemon.after ++ daemon.wants)
                && !lib.elem "locket-secrets.service" reader.systemd.services.sshd.after
              )
            ]
            [
              "readers"
              (!fails [ ])
            ]
            [
              "path grammar"
              (lib.all (path: fails [ (linked path) ]) [
                ""
                "/etc/netrc"
                ".config/../netrc"
                "./netrc"
                ".config//netrc"
              ])
            ]
            [
              "claimed path"
              (
                fails [ (linked ".zshrc") ]
                && fails [ { locket.secrets.api-token.path = ".config/git/credentials"; } ]
              )
            ]
            [
              "two kinds"
              (
                !evaluates fixture.dev-5 {
                  systemd.services.web.secrets.key = "derived";
                  systemd.services.other.secrets.key = "ed25519";
                }
              )
            ]
          ];

        # What each host requires: `dev-5`'s names, records, a DKIM record of its service's
        # signing key among them, buckets and firewall ports; every NixOS host's firewall admits
        # its endpoint's UDP port, net::PORT; the edge's every offered name and HTTPS; the
        # locket's own, of its `[locket] modules`, a record and no signing key; and the refusals
        # of what the types cannot state.
        requirements =
          let
            web = composed.dev-5.requirements;
            edge = composed.dev-3.requirements;
            endpoint = {
              start = 23566;
              end = 23566;
            };
          in
          holds "requirements" [
            [
              "names"
              (web.names == [ "www.example.com" ])
            ]
            [
              "ports"
              (
                web.ports == {
                  tcp = [
                    {
                      start = 22;
                      end = 22;
                    }
                    {
                      start = 8443;
                      end = 8443;
                    }
                  ];
                  udp = [
                    endpoint
                    {
                      start = 60000;
                      end = 60010;
                    }
                  ];
                }
              )
            ]
            [
              "endpoint"
              (
                lib.all (name: lib.elem endpoint composed.${name}.requirements.ports.udp) [
                  "dev-3"
                  "dev-5"
                  "local-server"
                ]
                && !(composed.laptop.requirements ? ports)
              )
            ]
            [
              "public key"
              (lib.elem {
                name = "web._domainkey.example.com";
                type = "TXT";
                value.public-key = "dkim";
              } web.records)
            ]
            [
              "unknown signing key"
              (
                refused fixture.dev-5 [ { systemd.services.web.secrets.dkim = lib.mkForce "derived"; } ] == [
                  "unknown signing key `dkim` of record `TXT web._domainkey.example.com`\nhelp: read it as `systemd.services.<service>.secrets.dkim = \"ed25519\"`"
                ]
              )
            ]
            [
              "edge"
              (lib.elem "imap.example.com" edge.names && lib.elem "www.example.com" edge.names)
            ]
            [
              "locket"
              (
                locket.config.locket.requirements == {
                  records = [
                    {
                      name = "_dmarc.example.com";
                      type = "TXT";
                      value = "v=DMARC1; p=reject";
                    }
                  ];
                }
              )
            ]
            [
              "locket signing key"
              (
                let
                  signed = locket.extendModules {
                    modules = [
                      {
                        locket.requires.records = [
                          {
                            name = "mail._domainkey.example.com";
                            type = "TXT";
                            value.public-key = "dkim";
                          }
                        ];
                      }
                    ];
                  };
                in
                !(builtins.tryEval (builtins.deepSeq signed.config.locket.requirements true)).success
              )
            ]
            [
              "prefix"
              (
                refused fixture.dev-5 [ { locket.units.web.append = lib.mkForce [ "Web/" ]; } ] == [
                  "invalid prefix `Web/` of unit `web`: expected names joined by `/`, each lowercase letters, digits and `-`"
                ]
              )
            ]
            [
              "unimplemented"
              (
                let
                  alone = fixture.dev-5.extendModules { specialArgs.systems.dev-5 = alone; };
                in
                refused alone [ ] == [
                  "unimplemented ingress of host `dev-5`\nhelp: enable on one host a module that sets `locket.ingress.controller`"
                ]
              )
            ]
            [
              "duplicate"
              (
                refused fixture.dev-5 [ { locket.units.copy.service = "web"; } ] == [
                  "duplicate unit of service `web`: `copy` and `web`"
                ]
              )
            ]
            [
              "builder"
              (
                let
                  alone = fixture.dev-3.extendModules { specialArgs.systems.dev-3 = alone; };
                in
                refused alone [ ] == [
                  "missing builder of platform `aarch64-linux` for host `dev-3`\nhelp: set `locket.builder.enable` on a host of that platform"
                ]
              )
            ]
            [
              "gateway"
              (
                refused fixture.dev-5 [
                  ../modules/gateway/nix/module.nix
                  { locket.units.web.serves = lib.mkForce [ ]; }
                ] == [
                  "unit `web` of ingress `www.example.com` does not serve `locket/http/1`\nhelp: add it to `locket.units.web.serves`"
                ]
              )
            ]
            [
              "configuration.json refuses"
              (!written (fixture.dev-5.extendModules { modules = [ { locket.units.copy.service = "web"; } ]; }))
            ]
          ];

        # Each host installs its locket's membership, which names the store hosts by id, and reads
        # the store hosts' names as `locket.roles.store`, the same on every host of either class;
        # the base system neither.
        membership =
          let
            installed = name: fixture.${name}.config.environment.etc."locket/membership.toml";
          in
          holds "membership" [
            [
              "installed"
              (lib.hasSuffix "membership.toml" (toString (installed "dev-5").source))
            ]
            [
              "stores"
              (lib.length fixture.dev-5.config.locket.membership.locket.stores == 2)
            ]
            [
              "roles"
              (lib.all (
                name:
                fixture.${name}.config.locket.roles.store == [
                  "dev-3"
                  "local-server"
                ]
              ) (lib.attrNames fixture))
            ]
            [
              "base"
              (!(base.config.environment.etc ? "locket/membership.toml") && base.config.locket.roles.store == [ ])
            ]
          ];

        # The Mac composes through nix-darwin: it is the builder of its platform, the unit
        # `builder`, which launchd runs on the credential the daemon places; launchd runs the
        # launcher as root, whose child is `locket-daemon`, logging to /Library/Logs; and its
        # users' homes are below /Users.
        darwin =
          let
            laptop = fixture.laptop.config;
            daemon = laptop.launchd.daemons.locket.serviceConfig;
            command = lib.last daemon.ProgramArguments;
          in
          holds "darwin" [
            [
              "launchd label"
              (daemon.Label == "org.nixos.locket")
            ]
            [
              "root"
              ((daemon.UserName or null) == null)
            ]
            [
              "launcher"
              (lib.hasInfix "-locket-launcher/bin/Locket /nix/store/" command)
            ]
            [
              "daemon"
              (lib.hasInfix "/bin/locket-daemon --config /nix/store/" command)
            ]
            [
              "log path"
              (daemon.StandardErrorPath == "/Library/Logs/locket.log")
            ]
            [
              "builder"
              (composed.laptop.units.builder.service == "locket-builder")
            ]
            [
              "builder's credential"
              (lib.hasInfix "--credential '/Library/Application Support/locket/secrets/units/builder'" (
                lib.last laptop.launchd.daemons.locket-builder.serviceConfig.ProgramArguments
              ))
            ]
            [
              "refused without a builder"
              (
                let
                  alone = fixture.laptop.extendModules {
                    modules = [ { locket.builder.enable = lib.mkForce false; } ];
                    specialArgs.systems.laptop = alone;
                  };
                in
                refused alone [ ] == [
                  "missing builder of platform `aarch64-darwin` for host `laptop`\nhelp: set `locket.builder.enable` on a host of that platform"
                ]
                && !written alone
              )
            ]
            [
              "homes"
              (laptop.users.users.dyl.home == "/Users/dyl")
            ]
          ];
      }
      // lib.optionalAttrs (system == "aarch64-linux") modules;
    };
}
