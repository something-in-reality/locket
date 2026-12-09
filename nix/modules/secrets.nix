# The settings of the component `secrets`, which it writes at /run/secrets/<name>, root's, as the
# host's users and services read them.
#
# locket.secrets: the settings the host's users read. For each name it states, each of the host's
# users reads a copy of their own at /run/secrets/<user>/<name>, and with a path also finds that
# path below their home linked to it. The unit `locket-secret-<user>-<name>` places the copy and the
# link. Its path unit starts it each time `secrets` writes the setting, and a switch starts it where
# the setting is already written.
#
# systemd.services.<unit>.secrets: the settings a service reads, each as the credential of its name
# (`LoadCredential=`). The unit starts only once each is written (`ConditionPathExists=`), and the
# path unit `locket-secrets-<unit>` restarts it, through `locket-restart@<unit>`, each time
# `secrets` writes one: the first write starts it, a later one restarts it with the new value.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  directory = "/run/secrets";

  # The services that read a secret, by unit.
  readers = lib.filterAttrs (_: service: service.secrets != [ ]) config.systemd.services;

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

  # Each copy the host places: a user, the name of a setting and its path below the user's home.
  copies = lib.concatMap (
    user:
    lib.mapAttrsToList (name: secret: {
      inherit user name;
      inherit (secret) path;
    }) config.locket.secrets
  ) config.locket.users;

  unit = copy: "locket-secret-${copy.user}-${copy.name}";
  setting = copy: "${directory}/${copy.name}";

  service =
    copy:
    let
      account = config.users.users.${copy.user};
      as = "${lib.getExe' pkgs.util-linux "runuser"} -u ${copy.user} --";
      link = "${account.home}/${copy.path}";
      own = "${directory}/${copy.user}";
    in
    {
      description = "${copy.user}'s copy of the secret ${copy.name}";
      wantedBy = [ "multi-user.target" ];
      unitConfig.ConditionPathExists = setting copy;
      serviceConfig.Type = "oneshot";
      script = ''
        install -d -m 0700 -o ${copy.user} -g ${account.group} ${own}
        install -m 0400 -o ${copy.user} -g ${account.group} ${setting copy} ${own}/${copy.name}
      ''
      + lib.optionalString (copy.path != null) ''
        ${as} mkdir -p ${lib.escapeShellArg (dirOf link)}
        ${as} ln -sfn ${own}/${copy.name} ${lib.escapeShellArg link}
      '';
    };
in
{
  options.locket.secrets = mkOption {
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
    description = "The settings of the component `secrets` the host's users read, by name, each `true` or `{ path = \"<path>\"; }`.";
  };

  options.systemd.services = mkOption {
    type = types.attrsOf (
      types.submodule (
        { config, ... }:
        {
          options.secrets = mkOption {
            type = types.listOf types.str;
            default = [ ];
            example = [ "resend-key" ];
            description = "The settings of the component `secrets` the service reads, each as the credential of its name.";
          };
          config = lib.mkIf (config.secrets != [ ]) {
            serviceConfig.LoadCredential = map (name: "${name}:${directory}/${name}") config.secrets;
            unitConfig.ConditionPathExists = map (name: "${directory}/${name}") config.secrets;
          };
        }
      )
    );
  };

  config = {
    systemd.services = {
      "locket-restart@" = {
        description = "restart of %i for a secret it reads";
        serviceConfig = {
          Type = "oneshot";
          ExecStart = "${config.systemd.package}/bin/systemctl restart %i.service";
        };
      };
    }
    // lib.listToAttrs (map (copy: lib.nameValuePair (unit copy) (service copy)) copies);
    systemd.paths =
      lib.listToAttrs (
        map (
          copy:
          lib.nameValuePair (unit copy) {
            wantedBy = [ "paths.target" ];
            pathConfig = {
              PathChanged = setting copy;
              Unit = "${unit copy}.service";
            };
          }
        ) copies
      )
      // lib.mapAttrs' (
        name: service:
        lib.nameValuePair "locket-secrets-${name}" {
          wantedBy = [ "paths.target" ];
          pathConfig = {
            PathChanged = map (secret: "${directory}/${secret}") service.secrets;
            Unit = "locket-restart@${name}.service";
          };
        }
      ) readers;
  };
}
