# locket.runner: the unit `runner`, `locket-runner` as its own user, which runs the host's apps,
# each a WebAssembly component of WASI worlds, in one engine. Each app's options become its entry
# of /etc/locket/runner.toml, its ingress names `locket.ingress.http` names to the unit, and its
# secrets the service's. A change to the configuration reloads the service, whose reload checks
# every component before it signals the process, so a component that does not load fails the
# switch; the system's build checks them first.
{
  config,
  lib,
  pkgs,
  inputs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.runner;
  toml = pkgs.formats.toml { };
  runner = lib.getExe' cfg.package "locket-runner";

  app = types.submodule {
    options = {
      component = mkOption {
        type = types.path;
        description = "The component's file: `component.wasm` of the package the app's flake builds.";
      };
      ingress = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "notes.example.com" ];
        description = "The host names the app's `wasi:http/handler` answers, each set in `locket.ingress.http` to the unit `runner`.";
      };
      config = mkOption {
        type = types.attrsOf types.str;
        default = { };
        description = "The settings `wasi:config/store` gives the app.";
      };
      secrets = mkOption {
        type = types.attrsOf (
          types.enum [
            "sealed"
            "derived"
            "ed25519"
            "p256"
          ]
        );
        default = { };
        example = {
          api-token = "sealed";
        };
        description = "The secrets `wasi:config/store` gives the app under their names, each of a kind as `systemd.services.<service>.secrets` states it, read by the service `locket-runner`.";
      };
      watch = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "entries" ];
        description = "The buckets whose entries the app's `wasi:keyvalue/watcher` is handed: its own, or another prefix's topic it reads.";
      };
      read = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "The prefixes of other units and apps whose topics the app opens as buckets, read-only.";
      };
      outgoing = mkOption {
        type = types.listOf (
          types.enum [
            "http"
            "sockets"
          ]
        );
        default = [ ];
        description = "The ways out the app is granted: `http`, `wasi:http/client`; `sockets`, `wasi:sockets` on the host's network.";
      };
      memory = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
        description = "The largest linear memory of an instance of the app, in bytes; the runner's own bound when null.";
      };
    };
  };

  # The runner's configuration, as `runner::Config` reads it.
  configuration = toml.generate "runner.toml" {
    apps = lib.mapAttrs (
      _: app:
      {
        inherit (app)
          component
          ingress
          config
          watch
          read
          outgoing
          ;
        secrets = lib.attrNames app.secrets;
      }
      // lib.optionalAttrs (app.memory != null) { inherit (app) memory; }
    ) cfg.apps;
  };
  path = "/etc/locket/runner.toml";
in
{
  options.locket.runner = {
    apps = mkOption {
      type = types.attrsOf app;
      default = { };
      description = "The apps the host runs, by name: each name a prefix of the locket's topics, whose buckets are its topics.";
    };
    package = mkOption {
      type = types.package;
      default = inputs.locket.packages.${pkgs.stdenv.hostPlatform.system}.locket-runner;
      defaultText = lib.literalExpression "inputs.locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-runner";
      description = "The package whose `locket-runner` the unit runs.";
    };
  };

  config = lib.mkIf (cfg.apps != { }) {
    locket.units.runner = {
      service = "locket-runner";
      append = lib.attrNames cfg.apps ++ [ "runner/${config.locket.name}" ];
      read = lib.unique (lib.concatMap (app: app.read) (lib.attrValues cfg.apps));
      serves = [ "locket/http/1" ];
    };
    locket.ingress.http = lib.listToAttrs (
      lib.concatMap (app: map (name: lib.nameValuePair name { unit = "runner"; }) app.ingress) (
        lib.attrValues cfg.apps
      )
    );

    environment.etc."locket/runner.toml".source = configuration;
    users.users.locket-runner = {
      isSystemUser = true;
      group = "locket-runner";
    };
    users.groups.locket-runner = { };

    systemd.services.locket-runner = {
      description = "locket's runner";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];
      secrets = lib.foldl' (secrets: app: secrets // app.secrets) { } (lib.attrValues cfg.apps);
      # The process reads its configuration at a fixed path, so a change to it reloads the unit
      # rather than restarting it.
      reloadTriggers = [ configuration ];
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${runner} run ${path}";
        # The reload fails, and with it the switch, when a component does not load.
        ExecReload = [
          "${runner} check ${path}"
          "${lib.getExe' pkgs.coreutils "kill"} -HUP $MAINPID"
        ];
        User = "locket-runner";
        Group = "locket-runner";
        Restart = "always";
        RestartSec = "5s";
        CapabilityBoundingSet = "";
        LockPersonality = true;
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectProc = "invisible";
        ProtectSystem = "strict";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_NETLINK"
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        UMask = "0077";
      };
    };

    # The system's build loads every component against its grants.
    system.checks = [
      (pkgs.runCommand "locket-runner-check" { } ''
        ${runner} check ${configuration}
        touch $out
      '')
    ];
  };
}
