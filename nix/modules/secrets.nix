# The sealed files a host of the class `class` reads, which `secrets`, the component on the host
# that places them, writes below /run/secrets, root's: a unit's at /run/secrets/<name>, a user's at
# /run/secrets/<user>/<name>. On NixOS /run is a memory filesystem; on a Mac it is nix-darwin's
# link to /private/var/run, which macOS clears at boot, and the kernel's daemon makes the
# directories at each start (darwin.nix).
#
# locket.secrets.services.<unit>.<name> = true: the sealed file
# `modules/<module>/<part>/secrets/<name>.secret` of a part the host is, which the service <unit>
# reads. The name is no user's. On NixOS <unit> is a systemd service, which reads the file as its
# credential <name> (`LoadCredential=`) and starts once each of its files is written
# (`ConditionPathExists=`); the path unit `locket-secrets-<unit>` acts on it each time one is
# written, through `locket-restart@<unit>` where multi-user.target wants the unit, which starts
# it where its condition skipped it and restarts it with the new value otherwise, and through
# `locket-try-restart@<unit>` where nothing wants it at boot, which restarts it only while it
# runs, so a write never runs a timer's oneshot. `secrets` writes a file only where its content
# changes. On a Mac <unit> is a launchd daemon, which reads /run/secrets/<name> as root; the
# launchd daemon `locket-secrets-<unit>` watches its files and restarts it (`launchctl kickstart
# -k`) each time one is written, or starts it where it does not run. A unit that is no launchd
# daemon is refused on a Mac.
#
# locket.secrets.users.<name> = true: the sealed file each of the host's users reads: the user's
# own `users/<user>/secrets/<name>.secret`, or else a part's of that name, at
# /run/secrets/<user>/<name>. The directory /run/secrets/<user> is root's, and an ACL on it gives
# the user each file written there to read: on NixOS its default ACL, which tmpfiles sets; on a
# Mac an inherited entry, which the kernel's daemon sets as it makes the directory.
#
# locket.requirements.secrets: what the host reads, as `deploy` reads it: the names its units
# read, each once, and the names each user reads, by user.
{ class }:
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.locket.secrets;
  directory = "/run/secrets";

  # The names each unit reads, by unit.
  readers = lib.filterAttrs (_: names: names != [ ]) (lib.mapAttrs (_: lib.attrNames) cfg.services);

  # The names the host's units read, each once.
  services = lib.sort lib.lessThan (lib.unique (lib.concatLists (lib.attrValues readers)));

  # The files `names` of the directory.
  files = map (name: "${directory}/${name}");

  # The verb of systemctl that acts on the unit `unit` when a file it reads is written: `restart`
  # where multi-user.target wants it, `try-restart` otherwise.
  verb =
    unit:
    if lib.elem "multi-user.target" config.systemd.services.${unit}.wantedBy then
      "restart"
    else
      "try-restart";

  nixos = {
    systemd.services =
      lib.mapAttrs (_: names: {
        serviceConfig.LoadCredential = map (name: "${name}:${directory}/${name}") names;
        unitConfig.ConditionPathExists = files names;
      }) readers
      // lib.listToAttrs (
        map
          (
            verb:
            lib.nameValuePair "locket-${verb}@" {
              description = "${verb} of %i for a secret it reads";
              serviceConfig = {
                Type = "oneshot";
                ExecStart = "${config.systemd.package}/bin/systemctl ${verb} %i.service";
              };
            }
          )
          [
            "restart"
            "try-restart"
          ]
      );

    systemd.paths = lib.mapAttrs' (
      unit: names:
      lib.nameValuePair "locket-secrets-${unit}" {
        wantedBy = [ "paths.target" ];
        pathConfig = {
          PathChanged = files names;
          Unit = "locket-${verb unit}@${unit}.service";
        };
      }
    ) readers;

    # Each user's directory, root's, which the user lists, and whose default ACL gives the user
    # each file written there to read. The ACL states its mask: tmpfiles sets the directory's
    # mode again at each run, which sets the mask to the mode's group bits, none.
    systemd.tmpfiles.settings.locket-secrets = lib.listToAttrs (
      map (
        user:
        lib.nameValuePair "${directory}/${user}" {
          d = {
            mode = "0700";
            user = "root";
            group = "root";
          };
          "a+".argument = "u:${user}:rx,m::rx,d:u:${user}:r,d:m::r";
        }
      ) config.locket.users
    );
  };

  darwin = {
    assertions = map (unit: {
      assertion = config.launchd.daemons ? ${unit};
      message = "`locket.secrets.services.${unit}` names `${unit}`, which is no launchd daemon of the host";
    }) (lib.attrNames readers);

    # Each daemon's restart: started each time a file it reads is written, it restarts the daemon,
    # or starts it where it does not run.
    launchd.daemons =
      lib.mapAttrs' (
        unit: names:
        lib.nameValuePair "locket-secrets-${unit}" {
          command = "/bin/launchctl kickstart -k ${lib.escapeShellArg "system/${config.launchd.daemons.${unit}.serviceConfig.Label}"}";
          serviceConfig = {
            WatchPaths = files names;
            RunAtLoad = false;
            KeepAlive = false;
          };
        }
      ) readers
      // {
        # Each user's directory, root's, made where it is absent, which the user lists, and whose
        # inherited entry gives the user each file written there to read.
        locket.script = lib.concatMapStrings (user: ''
          if [ ! -d ${directory}/${user} ]; then
            /usr/bin/install -d -o root -g wheel -m 0700 ${directory}/${user}
            /bin/chmod +a "user:${user} allow list,search" ${directory}/${user}
            /bin/chmod +a "user:${user} allow read,file_inherit,only_inherit" ${directory}/${user}
          fi
        '') config.locket.users;
      };
  };
in
{
  options.locket.secrets = {
    users = mkOption {
      type = types.attrsOf (types.enum [ true ]);
      default = { };
      example = {
        git-token = true;
      };
      description = "The sealed files each of the host's users reads, by name, each `true`: the user's own `users/<user>/secrets/<name>.secret`, or else a part's, at `/run/secrets/<user>/<name>`.";
    };

    services = mkOption {
      type = types.attrsOf (types.attrsOf (types.enum [ true ]));
      default = { };
      example = {
        stalwart.resend-key = true;
      };
      description = "The sealed files each service reads, by its unit and then the file's name, each `true`: `modules/<module>/<part>/secrets/<name>.secret` of a part the host is. On NixOS the unit is a systemd service, which reads the file as its credential of that name; on a Mac a launchd daemon, which reads it at /run/secrets/<name>.";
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

  config = lib.mkMerge [
    {
      assertions = map (name: {
        assertion = !lib.elem name config.locket.users;
        message = "secret `${name}` of `locket.secrets.services` is named as the user `${name}`, whose secrets are at `${directory}/${name}`";
      }) services;
    }
    { inherit nixos darwin; }.${class}
  ];
}
