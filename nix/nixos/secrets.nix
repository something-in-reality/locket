# The host's secrets on NixOS: locket-secrets.service, the one unit that opens them below
# services.locket.secrets, `/run/locket`; and systemd.services.<name>.secrets, the secrets a
# service reads, each sealed, derived or an Ed25519 signing key, which order the service after the opener, load into it
# as credentials, and restart it when a sealed one changes.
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

  # What reading `secrets`, each name's kind, gives a service.
  read =
    secrets:
    lib.mkIf (secrets != { }) {
      # Wanted and ordered after: the service's start waits for the secrets, and the service
      # restarts with its triggers alone, not each time locket-secrets.service runs again.
      wants = [ "locket-secrets.service" ];
      after = [ "locket-secrets.service" ];
      # Sealing is AES-SIV under the host's seed, deterministic, so a secret's sealed bytes
      # change exactly when its plaintext does; a derived secret changes with the seed alone.
      restartTriggers = lib.mapAttrsToList (
        name: _: config.locket.process.secrets.services.${name}.sealed.sealed
      ) (lib.filterAttrs (_: kind: kind == "sealed") secrets);
      serviceConfig.LoadCredential = lib.mapAttrsToList (name: _: "${name}:${link}/${name}") secrets;
    };

  # The unit that opens the host's secrets.
  opener = {
    description = "locket's secrets";
    wantedBy = [ "multi-user.target" ];
    # The seed at /boot/locket, which locket-credential.service writes on a host's first boot
    # from the volume labelled `locket`.
    wants = [ "locket-credential.service" ];
    after = [ "locket-credential.service" ];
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
        (toml.generate "locket-secrets.toml" { inherit (config.locket.process) secrets; })
        "--secrets"
        link
      ];
      # The seed the secrets are sealed under.
      LoadCredential = "locket:/boot/locket";
      # The unit writes below /run alone, and gives each user's secrets to the user.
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
    description = "The link to the directory locket-secrets.service opens the host's secrets into, on a ramfs: a service's at `<name>`, root's and read by root alone; a user's at `<user>/<name>`, the user's and read by the user alone.";
  };

  options.systemd.services = mkOption {
    type = types.attrsOf (
      types.submodule (
        { config, ... }:
        {
          options.secrets = mkOption {
            type = types.attrsOf (
              types.enum [
                "sealed"
                "derived"
                "ed25519"
              ]
            );
            default = { };
            example = {
              resend-key = "sealed";
              admin-password = "derived";
              dkim = "ed25519";
            };
            description = ''
              The secrets the service reads, by name, each of a kind: `sealed`, the own secret
              `modules/<module>/<part>/secrets/<name>.secret` of a module the host lists, which one
              module alone holds, else evaluation fails; or `derived`, 32 bytes the host derives
              from its seed and the name, as 64 lowercase hex digits, the same for one name across
              the host's services and across recreating the host, which no listed module may hold
              a file of; or `ed25519`, an Ed25519 signing key the host derives from its seed and
              the name in the same way, as an unencrypted PKCS#8 v1 PEM private key (RFC 8410),
              whose public key `locket.dns` publishes as a DKIM record (`dkim = "<name>"`). A name
              has one kind on a host, and is no user's name.

              The host opens each at `/run/locket/<name>`, root's. The service starts after
              `locket-secrets.service` has opened them, takes each through
              `LoadCredential=<name>:/run/locket/<name>`, which systemd copies at the service's
              start into its `$CREDENTIALS_DIRECTORY`, readable by the service's user alone, and
              restarts when a sealed one changes and on no other secret's change.

              The service reads a secret at `%d/<name>`. `EnvironmentFile=` is read before the
              credentials exist, so a service that takes a secret as its environment names
              `/run/locket/<name>`, which systemd reads as root, and lists the secret all the
              same.
            '';
          };
          config = read config.secrets;
        }
      )
    );
  };

  config = {
    # A ramfs, which never swaps: secrets stay in memory, as sops-nix and agenix keep theirs.
    systemd.mounts = [
      {
        description = "locket's secrets in memory";
        what = "ramfs";
        where = generations;
        type = "ramfs";
        options = "mode=0755";
      }
    ];

    systemd.services.locket-secrets = opener;
  };
}
