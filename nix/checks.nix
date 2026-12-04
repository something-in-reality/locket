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
        pkgs.runCommand name { passthru = { inherit composed; }; } (
          if failed == null then "touch $out" else throw "check `${name}` failed: ${lib.head failed}"
        );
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
        # The dependency graph deny.toml bans from: no ring.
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
      }
      // lib.optionalAttrs (system == "aarch64-linux") {
        # The base system of this platform, composed with no host.
        base = base.config.system.build.toplevel;

        # The configuration is read-only: a module that sets any of it fails to evaluate. What the
        # fixture's hosts state is the committed build/tests/composed, which `passthru.composed`
        # holds.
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
              (lib.all (name: committed name == composed.${name}) (lib.attrNames composed))
            ]
          ]);

        # A unit's service takes its credential as `locket`, placed at /run/locket/units/<unit>,
        # after the opener; a sealed secret without a file and two kinds of one name are refused.
        secrets =
          let
            web = fixture.dev-5.config;
            builder = fixture.local-server.config;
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
              "sealed without a file"
              (!evaluates fixture.dev-5 { systemd.services.web.secrets.missing = "sealed"; })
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

        # What each host requires: `dev-5`'s names, records, buckets and firewall ports; the edge's
        # every offered name and HTTPS; the locket's own, of its `[locket] modules`, none; and the
        # refusals of what the types cannot state.
        requirements =
          let
            web = composed.dev-5.requirements;
            edge = composed.dev-3.requirements;
            locket = self.lib.locket {
              configuration = rendered "locket";
              infrastructure = ../core/declaration/tests/fixture;
              inputs = { inherit (inputs) nixpkgs; };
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
                    {
                      start = 60000;
                      end = 60010;
                    }
                  ];
                }
              )
            ]
            [
              "edge"
              (lib.elem "imap.example.com" edge.names && lib.elem "www.example.com" edge.names)
            ]
            [
              "locket"
              (locket.config.locket.requirements == { })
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

        # Each host installs its locket's membership, and the first store host alone holds the log.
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
              "log"
              (fixture.dev-3.config.locket.log != null && fixture.dev-5.config.locket.log == null)
            ]
            [
              "base"
              (!(base.config.environment.etc ? "locket/membership.toml"))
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
