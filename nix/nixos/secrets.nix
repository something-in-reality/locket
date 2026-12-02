# The host's secrets on NixOS: belmont-secrets.service, the one unit that opens them, below
# services.belmont.secrets; and systemd.services.<name>.belmont.secrets, through which a unit reads
# them, ordered after that unit and restarted when a secret it reads changes.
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
  link = config.services.belmont.secrets;

  # Each of the host's secrets by its path below the link, `<owner>/<path>`.
  secrets = lib.listToAttrs (
    map (file: lib.nameValuePair "${file.owner}/${file.path}" file) config.belmont.process.files
  );

  # The sealed bytes of the secret `name`, which the unit `unit` reads. Sealing is AES-SIV under
  # the host's seed, deterministic, so they change exactly when the secret's plaintext, its
  # source or its path does.
  sealed =
    unit: name:
    (secrets.${name}
      or (throw "secret `${name}`, which `${unit}.service` reads, is not among the host's secrets")
    ).secret.sealed;
in
{
  options.services.belmont.secrets = mkOption {
    type = types.path;
    default = "/run/belmont-secrets";
    readOnly = true;
    internal = true;
    description = "The link to the directory belmont-secrets.service opens the host's secrets into, each at `<owner>/<path>`.";
  };

  options.systemd.services = mkOption {
    type = types.attrsOf (
      types.submodule (
        { name, config, ... }: {
          options.belmont = {
            secrets = mkOption {
              type = types.attrsOf types.str;
              default = { };
              example = lib.literalExpression ''
                {
                  environment = "dyl/.config/stalwart/environment";
                  relay-key = "dyl/.config/stalwart/relay-key";
                }
              '';
              description = ''
                The host's secrets the unit reads, each by its path below
                {option}`services.belmont.secrets`, `<owner>/<path>`, under the name of its
                credential. The unit starts after `belmont-secrets.service` has opened them,
                restarts when one of them changes and on no other secret's change, and takes each through
                `LoadCredential=`: systemd copies it at the unit's start into the unit's
                `$CREDENTIALS_DIRECTORY`, as `%d/<name>`, readable by the unit's user alone. A unit
                reads its secrets there; one that can read a secret only from a path of its own,
                as `EnvironmentFile=` does, reads it at
                `''${config.services.belmont.secrets}/<owner>/<path>`.

                The mail module's server:

                ```nix
                systemd.services.stalwart = {
                  belmont.secrets = {
                    environment = "dyl/.config/stalwart/environment";
                    relay-key = "dyl/.config/stalwart/relay-key";
                  };
                  serviceConfig.EnvironmentFile =
                    "''${config.services.belmont.secrets}/dyl/.config/stalwart/environment";
                };
                ```

                It reads `relay-key` at `%d/relay-key`.
              '';
            };
            reload = mkOption {
              type = types.bool;
              default = false;
              description = ''
                Whether a change to one of the unit's secrets reloads the unit rather than
                restarting it, for a unit whose reload reads its secrets again. systemd refreshes
                the unit's credentials as it reloads it (`RefreshOnReload=credentials`).
              '';
            };
          };

          config = lib.mkIf (config.belmont.secrets != { }) (
            let
              triggers = lib.mapAttrsToList (_: sealed name) config.belmont.secrets;
            in
            {
              # Wanted and ordered after: the unit's start waits for the secrets, and the unit
              # restarts with its triggers alone, not each time belmont-secrets.service runs again.
              wants = [ "belmont-secrets.service" ];
              after = [ "belmont-secrets.service" ];
              restartTriggers = lib.mkIf (!config.belmont.reload) triggers;
              reloadTriggers = lib.mkIf config.belmont.reload triggers;
              serviceConfig = {
                LoadCredential = lib.mapAttrsToList (
                  credential: secret: "${credential}:${link}/${secret}"
                ) config.belmont.secrets;
                RefreshOnReload = lib.mkIf config.belmont.reload "credentials";
              };
            }
          );
        }
      )
    );
  };

  config.systemd.services.belmont-secrets = {
    description = "belmont's secrets";
    wantedBy = [ "multi-user.target" ];
    # Each user's hjem activation links that user's secrets to their place below the link.
    before = map (user: "hjem-activate@${user}.service") config.belmont.users;
    # Its command names the secrets, so a switch that changes one runs it again, in place: the
    # link swaps to the new generation and stopping the unit removes nothing.
    stopIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = utils.escapeSystemdExecArgs [
        (lib.getExe config.services.belmont.package)
        "secrets"
        "--files"
        (toml.generate "belmont-secrets.toml" { inherit (config.belmont.process) files; })
        "--secrets"
        link
      ];
      # The seed the secrets are sealed under.
      LoadCredential = "belmont:/boot/belmont";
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
}
