# The secrets a NixOS host reads, which its opener, the component on the host that exports
# `locket:secrets/opener`, writes below /run/secrets, root's: a service's at /run/secrets/<name>, a
# user's at /run/secrets/<user>/<name>. Each is sealed in a file of the locket.
#
# systemd.services.<unit>.secrets.<name> = true: the secrets the service reads, by name, each the
# own secret `modules/<module>/<part>/secrets/<name>.secret` of a module the host takes. A name is
# no user's name. The service reads each as the credential of its name (`LoadCredential=`); it
# starts only once each is written (`ConditionPathExists=`), and the path unit
# `locket-secrets-<unit>` restarts it, through `locket-restart@<unit>`, each time one is written:
# the first write starts it, a later one restarts it with the new value.
#
# locket.secrets.<name> = true | { path; }: the secrets each of the host's users reads: the user's
# own `users/<user>/secrets/<name>.secret`, or else a module's of that name. The default ACL
# tmpfiles sets on /run/secrets/<user> gives the user each file written there to read. With a
# path, the unit `locket-secret-<user>-<name>` links that path below the user's home to the user's
# copy each time it is written.
#
# locket.opened: what the host reads, as `deploy` returns it: the names its services read, and
# the names each user reads, by user.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  directory = "/run/secrets";

  # The names each service reads, by unit.
  readers = lib.filterAttrs (_: names: names != [ ]) (
    lib.mapAttrs (_: service: lib.attrNames service.secrets) config.systemd.services
  );

  # The names the host's services read, each once. A name named as a user is fails evaluation.
  services =
    let
      named = lib.unique (lib.concatLists (lib.attrValues readers));
      user = lib.findFirst (name: lib.elem name config.locket.users) null named;
    in
    if user != null then
      throw "secret `${user}` of `systemd.services.<unit>.secrets` is named as the user `${user}`, whose secrets are at `${directory}/${user}`"
    else
      lib.sort lib.lessThan named;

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

  # Each link the host places: a user, the name of a secret, and its path below the user's home.
  links = lib.concatMap (
    user:
    lib.mapAttrsToList (name: secret: {
      inherit user name;
      inherit (secret) path;
    }) (lib.filterAttrs (_: secret: secret.path != null) config.locket.secrets)
  ) config.locket.users;

  unit = link: "locket-secret-${link.user}-${link.name}";
  copy = link: "${directory}/${link.user}/${link.name}";

  service =
    link:
    let
      account = config.users.users.${link.user};
      as = "${lib.getExe' pkgs.util-linux "runuser"} -u ${link.user} --";
      path = "${account.home}/${link.path}";
    in
    {
      description = "the link to ${link.user}'s secret ${link.name}";
      wantedBy = [ "multi-user.target" ];
      unitConfig.ConditionPathExists = copy link;
      serviceConfig.Type = "oneshot";
      script = ''
        ${as} mkdir -p ${lib.escapeShellArg (dirOf path)}
        ${as} ln -sfn ${copy link} ${lib.escapeShellArg path}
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
    description = "The sealed secrets each of the host's users reads, by name, each `true` or `{ path = \"<path>\"; }`.";
  };

  options.locket.opened = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    description = "What the host reads, as `deploy` returns it: the names its services read, and each user's names.";
    default = {
      inherit services;
      users = lib.genAttrs config.locket.users (_: lib.attrNames config.locket.secrets);
    };
  };

  options.systemd.services = mkOption {
    type = types.attrsOf (
      types.submodule (
        { config, ... }:
        {
          options.secrets = mkOption {
            type = types.attrsOf (types.enum [ true ]);
            default = { };
            example.resend-key = true;
            description = "The secrets the service reads, by name, each `true`, each as the credential of its name.";
          };
          config = lib.mkIf (config.secrets != { }) {
            serviceConfig.LoadCredential = map (name: "${name}:${directory}/${name}") (
              lib.attrNames config.secrets
            );
            unitConfig.ConditionPathExists = map (name: "${directory}/${name}") (
              lib.attrNames config.secrets
            );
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
    // lib.listToAttrs (map (link: lib.nameValuePair (unit link) (service link)) links);
    systemd.paths =
      lib.listToAttrs (
        map (
          link:
          lib.nameValuePair (unit link) {
            wantedBy = [ "paths.target" ];
            pathConfig = {
              PathChanged = copy link;
              Unit = "${unit link}.service";
            };
          }
        ) links
      )
      // lib.mapAttrs' (
        name: names:
        lib.nameValuePair "locket-secrets-${name}" {
          wantedBy = [ "paths.target" ];
          pathConfig = {
            PathChanged = map (secret: "${directory}/${secret}") names;
            Unit = "locket-restart@${name}.service";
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
  };
}
