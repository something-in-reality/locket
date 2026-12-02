# The host's secrets on NixOS: locket-secrets.service, the one unit that opens them below
# services.locket.secrets, `/run/locket`; and locket.secrets, the named secrets each unit reads,
# which order the unit after the opener, load into it as credentials, and restart it when one of
# them changes.
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  inherit (lib) mkOption types;
  toml = pkgs.formats.toml { };
  link = config.services.locket.secrets;

  # The generations the link names one of, on a ramfs: secrets stay in memory and never reach
  # swap, which a tmpfs may write its pages to.
  generations = "${link}.d";

  # The sealed bytes of the named secret `name`, which the unit `unit` reads. Sealing is AES-SIV
  # under the host's seed, deterministic, so they change exactly when the secret's plaintext or
  # its source does.
  sealed =
    unit: name:
    (config.locket.process.secrets.${name}
      or (throw "secret `${name}`, which `${unit}.service` reads, is not among the host's named secrets")
    ).sealed;

  # The named secrets one unit reads, and whether it reloads rather than restarts when one
  # changes.
  reader = types.submodule {
    options = {
      names = mkOption {
        type = types.listOf types.str;
        description = "The named secrets the unit reads, each a module's `secrets/<name>.secret`.";
      };
      reload = mkOption {
        type = types.bool;
        default = false;
        description = "Whether a change to one of the unit's secrets reloads the unit, refreshing its credentials (`RefreshOnReload=credentials`), rather than restarting it: for a unit whose reload reads its credentials again.";
      };
    };
  };

  # What reading `secrets` gives the unit `unit`.
  read =
    unit: secrets:
    let
      names = lib.unique secrets.names;
      triggers = map (sealed unit) names;
    in
    {
      # Wanted and ordered after: the unit's start waits for the secrets, and the unit restarts
      # with its triggers alone, not each time locket-secrets.service runs again.
      wants = [ "locket-secrets.service" ];
      after = [ "locket-secrets.service" ];
      restartTriggers = lib.mkIf (!secrets.reload) triggers;
      reloadTriggers = lib.mkIf secrets.reload triggers;
      serviceConfig = {
        LoadCredential = map (name: "${name}:${link}/${name}") names;
        RefreshOnReload = lib.mkIf secrets.reload "credentials";
      };
    };

  # The unit that opens the host's secrets.
  opener = {
    description = "locket's secrets";
    wantedBy = [ "multi-user.target" ];
    # Each user's hjem activation links that user's secrets to their place below the link.
    before = map (user: "hjem-activate@${user}.service") config.locket.users;
    unitConfig.RequiresMountsFor = [ generations ];
    # Its command names the secrets, so a switch that changes one runs it again, in place: the
    # link swaps to the new generation and stopping the unit removes nothing.
    stopIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = utils.escapeSystemdExecArgs [
        (lib.getExe config.services.locket.package)
        "secrets"
        "--config"
        (toml.generate "locket-secrets.toml" { inherit (config.locket.process) files secrets; })
        "--secrets"
        link
      ];
      # The seed the secrets are sealed under.
      LoadCredential = "locket:/boot/locket";
      # The unit writes below /run alone, and gives each owner its files: it chowns them, then
      # changes the mode of and removes directories its owners hold.
      ProtectSystem = "strict";
      ReadWritePaths = [ "/run" ];
      ProtectHome = true;
      PrivateTmp = true;
      PrivateDevices = true;
      PrivateNetwork = true;
      CapabilityBoundingSet = [
        "CAP_CHOWN"
        "CAP_DAC_OVERRIDE"
        "CAP_FOWNER"
      ];
      NoNewPrivileges = true;
      # The journal and the name service, over their sockets.
      RestrictAddressFamilies = [ "AF_UNIX" ];
      RestrictNamespaces = true;
      RestrictRealtime = true;
      RestrictSUIDSGID = true;
      LockPersonality = true;
      MemoryDenyWriteExecute = true;
      ProtectClock = true;
      ProtectControlGroups = true;
      ProtectHostname = true;
      ProtectKernelLogs = true;
      ProtectKernelModules = true;
      ProtectKernelTunables = true;
      ProtectProc = "invisible";
      ProcSubset = "pid";
      SystemCallArchitectures = "native";
      SystemCallFilter = [ "@system-service" ];
    };
  };
in
{
  options.services.locket.secrets = mkOption {
    type = types.path;
    default = "/run/locket";
    readOnly = true;
    internal = true;
    description = "The link to the directory locket-secrets.service opens the host's secrets into, on a ramfs: each named secret at `<name>`, root's and read by root alone, and each managed file at `home/<owner>/<path>`.";
  };

  options.locket = mkOption {
    type = types.submodule {
      options.secrets = mkOption {
        type = types.attrsOf (types.coercedTo (types.listOf types.str) (names: { inherit names; }) reader);
        default = { };
        example = lib.literalExpression ''
          {
            stalwart = [
              "environment"
              "relay-key"
            ];
            mailbox = {
              names = [ "password" ];
              reload = true;
            };
          }
        '';
        description = ''
          The named secrets each systemd service reads, by the service's name: a list of names,
          each a module's `secrets/<name>.secret`; or `{ names = [ … ]; reload = true; }` for a
          service whose reload reads its credentials again. The service starts after
          `locket-secrets.service` has opened them, takes each through `LoadCredential=` under
          its name, which systemd copies at the service's start into the service's
          `$CREDENTIALS_DIRECTORY`, readable by the service's user alone, and restarts, or
          reloads, when one of them changes and on no other secret's change.

          A service reads a secret at `%d/<name>`. `EnvironmentFile=` is read before the
          credentials exist, so a service that takes a secret as its environment names
          `/run/locket/<name>`, which systemd reads as root, and lists the name all the same.
          The mail module's server:

          ```nix
          locket.secrets.stalwart = [
            "environment"
            "relay-key"
          ];
          systemd.services.stalwart.serviceConfig.EnvironmentFile = "/run/locket/environment";
          ```
        '';
      };
    };
  };

  config = {
    systemd.mounts = [
      {
        description = "locket's secrets in memory";
        what = "ramfs";
        where = generations;
        type = "ramfs";
        options = "mode=0755";
      }
    ];

    systemd.services = lib.mapAttrs read config.locket.secrets // {
      locket-secrets = opener;
    };
  };
}
