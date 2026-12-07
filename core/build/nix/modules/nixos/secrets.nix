# The host's secrets on NixOS.
#
# - systemd.services.<name>.secrets: the secrets a service reads, each sealed, derived, a signing
#   key, a token or a unit's credential. They order the service after the opener, load into it as
#   credentials, a token excepted, which its group reads in place, and restart it when a sealed
#   one changes.
# - locket-secrets-refresh.timer: where the host opens a token, the opener runs again every 30
#   minutes, within a token's hour.
# - locket.opened: the secrets the host reads, of those it may read, so its system holds no
#   other; and each unit, whose service takes its `Credential<Unit>` as the credential `locket`.
# - locket-secrets.service: the one unit that opens them below services.locket.secrets,
#   `/run/locket`.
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

  # Each name of systemd.services.<unit>.secrets with its kind and the unit that states it first.
  # A name read as two kinds, or named like a user whose secrets are at `/run/locket/<user>`,
  # fails evaluation, naming both.
  top = config;
  services =
    let
      stated = lib.concatLists (
        lib.mapAttrsToList (
          unit: service: lib.mapAttrsToList (name: kind: { inherit unit name kind; }) service.secrets
        ) config.systemd.services
      );
    in
    lib.mapAttrs (
      name: secrets:
      let
        first = lib.head secrets;
        other = lib.findFirst (secret: secret.kind != first.kind) null secrets;
      in
      if other != null then
        throw "conflicting kinds of secret `${name}`: `${kindOf first}` at ${at first} and `${kindOf other}` at ${at other}"
      else if lib.elem name config.locket.users then
        throw "secret `${name}` at ${at first} is named like user `${name}`\nhelp: rename the secret, user secrets are at `/run/locket/${name}`"
      else
        first
    ) (lib.groupBy (secret: secret.name) stated);
  at = secret: "`systemd.services.${secret.unit}.secrets.${secret.name}`";
  kindOf = secret: if builtins.isAttrs secret.kind then "token" else secret.kind;

  # The group that reads the token `name`.
  group = name: "locket-token-${name}";
  tokens = lib.filterAttrs (_: secret: builtins.isAttrs secret.kind) services;

  # A service's secret as the opener reads it: a sealed one as `{ sealed = <secret>; }`, which a
  # listed module's own file must hold; a derived one or a signing key as its kind, which none
  # may hold. A unit's credential is placed apart, at `units/<unit>`, and holds no file.
  inherit (config.locket) readable;
  opened =
    secret:
    if secret.kind == "sealed" then
      {
        sealed =
          readable.services.${secret.name}
            or (throw "secret `${secret.name}` at ${at secret} not found in any module of the host\nhelp: seal it with `locket seal modules/<module>/<part>/secrets/${secret.name}.secret`");
      }
    else if builtins.isAttrs secret.kind then
      {
        token = secret.kind.token // {
          group = group secret.name;
        };
      }
    else if readable.services ? ${secret.name} then
      throw "derived secret `${secret.name}` at ${at secret} has the sealed file `${
        lib.head readable.services.${secret.name}."associated-data"
      }`\nhelp: read it as `sealed` or remove the file"
    else
      secret.kind;

  # What reading `secrets`, each name's kind, gives a service.
  read =
    service: secrets:
    lib.mkIf (secrets != { }) {
      # Wanted and ordered after: the service's start waits for the secrets, and the service
      # restarts with its triggers alone, not each time locket-secrets.service runs again.
      wants = [ "locket-secrets.service" ];
      after = [ "locket-secrets.service" ];
      # Sealing is AES-SIV under the host's seed, deterministic, so a secret's sealed bytes
      # change exactly when its plaintext does; a derived secret changes with the seed alone.
      restartTriggers = lib.mapAttrsToList (
        name: _: config.locket.opened.services.${name}.sealed.sealed
      ) (lib.filterAttrs (_: kind: kind == "sealed") secrets);
      serviceConfig.LoadCredential = lib.mapAttrsToList (
        name: kind:
        if kind == "credential" then
          "${name}:${link}/units/${unitOf service}"
        else
          "${name}:${link}/${name}"
      ) (lib.filterAttrs (_: kind: !builtins.isAttrs kind) secrets);
      serviceConfig.SupplementaryGroups = map group (
        lib.attrNames (lib.filterAttrs (_: builtins.isAttrs) secrets)
      );
    };

  # The unit whose service `service` is.
  unitOf =
    service:
    lib.findFirst (unit: top.locket.units.${unit}.service == service)
      (throw "secret of kind `credential` at `systemd.services.${service}`: `${service}` is no unit's service")
      (lib.attrNames top.locket.units);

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
        (lib.getExe' config.services.locket.package "locket-daemon")
        "secrets"
        "--config"
        (toml.generate "locket-secrets.toml" config.locket.opened)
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
        { name, config, ... }:
        {
          options.secrets = mkOption {
            type = types.attrsOf (
              types.either
                (types.enum [
                  "sealed"
                  "derived"
                  "ed25519"
                  "p256"
                  "credential"
                ])
                (
                  types.submodule {
                    options.token = mkOption {
                      description = "The token's subject and audience.";
                      type = types.submodule {
                        options = {
                          subject = mkOption {
                            type = types.str;
                            description = "The token's subject.";
                          };
                          audience = mkOption {
                            type = types.str;
                            description = "The token's audience.";
                          };
                        };
                      };
                    };
                  }
                )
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
              whose public key a record `{ public-key = "<name>"; }` of `locket.requires.records`
              publishes, as a DKIM record does; or
              `p256`, a P-256 ECDSA signing key the host derives in the same way, as an
              unencrypted PKCS#8 PEM private key; or `credential`, the `Credential<Unit>` of the
              unit whose service this is, which the host derives from its own, placed at
              `/run/locket/units/<unit>`, which `locket.units` sets as `locket` of each unit's
              service; or `{ token = { subject; audience; }; }`, an OIDC ID token of that
              subject for that audience (`identity::token`) signed with the `p256` key of the
              name, valid for an hour, which the host opens again every 30 minutes at
              `/run/locket/<name>`, given to the group `locket-token-<name>`, which the module
              stating it declares and the service joins and reads it in place by. A name has one kind on a host, and is no user's
              name.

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
          config = read name config.secrets;
        }
      )
    );
  };

  config = {
    # Each service's secrets, each of the host's users' of those locket.secrets names, and each
    # unit, whose credential its service takes as `locket`.
    locket.opened = {
      services = lib.mapAttrs (_: opened) (
        lib.filterAttrs (_: secret: secret.kind != "credential") services
      );
      users = lib.genAttrs config.locket.users (
        user: lib.intersectAttrs config.locket.secrets (readable.users.${user} or { })
      );
      units = lib.attrNames config.locket.units;
    };
    systemd.services =
      lib.mapAttrs' (
        _: unit: lib.nameValuePair unit.service { secrets.locket = "credential"; }
      ) config.locket.units
      // {
        locket-secrets = opener;
        # The opener run again, which signs each token anew; its timer starts it where the host
        # opens a token.
        locket-secrets-refresh = {
          description = "locket's secrets opened again";
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${config.systemd.package}/bin/systemctl try-restart locket-secrets.service";
          };
        };
      };
    systemd.timers.locket-secrets-refresh = lib.mkIf (tokens != { }) {
      description = "locket's secrets opened again within a token's hour";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnActiveSec = "30min";
        OnUnitActiveSec = "30min";
        AccuracySec = "1min";
      };
    };
    # The groups are the stating module's to declare: `users.groups` is read in evaluating the
    # services that state the tokens.
    assertions = lib.mapAttrsToList (name: secret: {
      assertion = config.users.groups ? ${group name};
      message = "token `${name}` at ${at secret} has no group `${group name}`\nhelp: declare `users.groups.${group name}`";
    }) tokens;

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
  };
}
