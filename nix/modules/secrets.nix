# The sealed files a NixOS host reads, which `secrets`, the component on the host that places
# them, writes below /run/secrets, root's: a unit's at /run/secrets/<name>, a user's at
# /run/secrets/<user>/<name>.
#
# locket.secrets.services.<unit>.<name> = true: the sealed file
# `modules/<module>/<part>/secrets/<name>.secret` of a part the host is, which the systemd service
# <unit> reads as its credential <name> (`LoadCredential=`). The unit is one a module defines, and
# the name is no user's. The service starts once each of its files is written
# (`ConditionPathExists=`), and the path unit `locket-secrets-<unit>` restarts it, through
# `locket-restart@<unit>`, each time one is written: the first write starts it, a later one
# restarts it with the new value.
#
# locket.secrets.users.<name> = true | { path; }: the sealed file each of the host's users reads:
# the user's own `users/<user>/secrets/<name>.secret`, or else a part's of that name. The default
# ACL tmpfiles sets on /run/secrets/<user> gives the user each file written there to read. With a
# path, hjem links that path below the user's home to the user's copy.
#
# locket.requirements.secrets: what the host reads, as `deploy` reads it: the names its units
# read, each once, and the names each user reads, by user.
{
  config,
  lib,
  options,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.secrets;
  directory = "/run/secrets";

  # The names each unit reads, by unit.
  readers = lib.filterAttrs (_: names: names != [ ]) (lib.mapAttrs (_: lib.attrNames) cfg.services);

  # The names the host's units read, each once.
  services = lib.sort lib.lessThan (lib.unique (lib.concatLists (lib.attrValues readers)));

  # Whether a module other than this one defines the unit `unit`, under the conditions that hold.
  defined =
    unit:
    lib.any (
      definition:
      definition.file != toString ./secrets.nix
      && lib.any (value: value ? ${unit}) (lib.dischargeProperties definition.value)
    ) options.systemd.services.definitionsWithLocations;

  # A path below a home: relative, of plain components, without `.`, `..` or empty ones.
  relative =
    types.addCheck types.str (
      path:
      !lib.hasPrefix "/" path
      && lib.all (
        part:
        !lib.elem part [
          ""
          "."
          ".."
        ]
      ) (lib.splitString "/" path)
    )
    // {
      description = "relative path of plain components";
    };

  # The users' files that are linked below their homes, by name.
  linked = lib.filterAttrs (_: secret: secret.path != null) cfg.users;
in
{
  options.locket.secrets = {
    users = mkOption {
      type = types.attrsOf (
        types.coercedTo (types.enum [ true ]) (_: { }) (
          types.submodule {
            options.path = mkOption {
              type = types.nullOr relative;
              default = null;
              description = "The path below each reading user's home linked to their copy.";
            };
          }
        )
      );
      default = { };
      example = {
        git-token = true;
        nix-token.path = ".config/nix/nix.conf";
      };
      description = "The sealed files each of the host's users reads, by name, each `true` or `{ path = \"<path>\"; }`: the user's own `users/<user>/secrets/<name>.secret`, or else a part's.";
    };

    services = mkOption {
      type = types.attrsOf (types.attrsOf (types.enum [ true ]));
      default = { };
      example = {
        stalwart.resend-key = true;
      };
      description = "The sealed files each systemd service reads, by its unit and then the file's name, each `true`: `modules/<module>/<part>/secrets/<name>.secret` of a part the host is, the service's credential of that name.";
    };
  };

  options.locket.requirements.secrets = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    default = {
      inherit services;
      users = lib.genAttrs config.locket.users (_: lib.attrNames cfg.users);
    };
    description = "The sealed files the host reads, as `deploy` reads them: the names its units read, and each user's names.";
  };

  config = {
    assertions =
      map (unit: {
        assertion = defined unit;
        message = "unit `${unit}` of `locket.secrets.services` is defined by no module";
      }) (lib.attrNames readers)
      ++ map (name: {
        assertion = !lib.elem name config.locket.users;
        message = "secret `${name}` of `locket.secrets.services` is named as the user `${name}`, whose secrets are at `${directory}/${name}`";
      }) services;

    systemd.services =
      lib.mapAttrs (_: names: {
        serviceConfig.LoadCredential = map (name: "${name}:${directory}/${name}") names;
        unitConfig.ConditionPathExists = map (name: "${directory}/${name}") names;
      }) readers
      // {
        "locket-restart@" = {
          description = "restart of %i for a secret it reads";
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${config.systemd.package}/bin/systemctl restart %i.service";
          };
        };
      };

    systemd.paths = lib.mapAttrs' (
      unit: names:
      lib.nameValuePair "locket-secrets-${unit}" {
        wantedBy = [ "paths.target" ];
        pathConfig = {
          PathChanged = map (name: "${directory}/${name}") names;
          Unit = "locket-restart@${unit}.service";
        };
      }
    ) readers;

    # Each user's directory, root's, which the user lists, and whose default ACL gives the user
    # each file written there to read.
    systemd.tmpfiles.settings.locket-secrets = lib.listToAttrs (
      map (
        user:
        lib.nameValuePair "${directory}/${user}" {
          d = {
            mode = "0700";
            user = "root";
            group = "root";
          };
          "a+".argument = "u:${user}:rx,d:u:${user}:r";
        }
      ) config.locket.users
    );

    hjem.users = lib.genAttrs config.locket.users (user: {
      files = lib.mapAttrs' (
        name: secret: lib.nameValuePair secret.path { source = "${directory}/${user}/${name}"; }
      ) linked;
    });
  };
}
