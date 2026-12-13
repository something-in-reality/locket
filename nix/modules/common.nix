# What a host of either class states to locket, which nixos.nix and darwin.nix import.
#
# lib.outputs sets, as the locket's file states them: `locket.roles`, `locket.users`, `locket.name`
# and `locket.relay`. A system of no locket, as the base image, has no role, no user, no name and
# no relay. A system of a locket installs its host file at /etc/locket/host.toml: the
# locket's name, the host's, and the relay's where the locket states one; the `locket` command
# reads it on a machine that holds none of the locket's files.
#
# A module sets:
#
# - `locket.hostnames.<hostname>`: each port the edge serves the hostname on, forwarded to a port
#   of the host, and the DNS records the hostname carries.
# - `locket.secrets.<name> = { }`: a sealed file the host reads, which the `secrets` component
#   places at `locket.secrets.<name>.path`. With `owner`, the user who reads it: the user's own
#   `users/<owner>/secrets/<name>.secret`, or else a part's of that name; without, a part's. A
#   unit reads it by its own `LoadCredential=`. Each unit in its `restartUnits` is restarted each
#   time the file is written: a systemd unit on NixOS (nixos.nix), a daemon of `launchd.daemons`
#   on a Mac (darwin.nix).
# - `locket.port`: the UDP port the host's endpoint binds.
#
# A key of `locket.hostnames.<hostname>.ports` that is no port's number is refused by the option's
# type, which names the hostname.
# - `locket.buckets.<name>`: a bucket of a vendor's account the host's services write, made by the
#   provider of `accounts/<vendor>/<account>.toml`, whose one writer is `secrets` on the host. The
#   `secrets` component places at `locket.buckets.<name>.directory` the vendor's credential, its
#   `environment` (`KEY=value` lines, which a unit reads by `EnvironmentFile=`) and `url`, and a
#   token it keeps fresh, which the vendor's exchange takes in place of a stored key.
#
# It states, read-only, what nixos.nix and darwin.nix read of the sealed files:
# `locket.secretsDirectory`, the one directory the `secrets` component's grant names, and
# `locket.secretOwners`.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  directory = config.locket.secretsDirectory;
  owners = config.locket.secretOwners;

  record = types.submodule {
    options = {
      type = mkOption {
        type = types.enum [
          "A"
          "AAAA"
          "CAA"
          "CNAME"
          "MX"
          "NS"
          "SRV"
          "TLSA"
          "TXT"
        ];
        description = "The record's type.";
      };
      value = mkOption {
        type = types.str;
        example = "10 mail.example.org";
        description = "The record's data in its type's presentation format.";
      };
    };
  };
in
{
  options.locket = {
    port = mkOption {
      type = types.port;
      default = 23566;
      description = "The UDP port the host's endpoint binds.";
    };

    roles = mkOption {
      type = types.listOf (
        types.enum [
          "log"
          "object"
          "builder"
          "edge"
        ]
      );
      default = [ ];
      description = "The host's roles, as the locket's file states them: `log` keeps the log, `object` keeps the objects the log names, `builder` realises the derivations of its platform, `edge` is reachable from the internet.";
    };

    users = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "The host's users, as the locket's file states them, each `users/<user>/`.";
    };

    name = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The locket's name: `[locket] name`, or the stem of a chain's file.";
    };

    relay = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The DNS name the locket's relay is served at, as the locket's file states it.";
    };

    hostnames = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            ports = mkOption {
              type =
                types.addCheck (types.attrsOf types.port) (
                  ports:
                  lib.all (port: builtins.match "0|[1-9][0-9]*" port != null && types.port.check (lib.toInt port)) (
                    lib.attrNames ports
                  )
                )
                // {
                  description = "attribute set of port, by port number";
                };
              default = { };
              example = {
                "443" = 10443;
              };
              description = "Each port of the host the edge forwards the hostname to, by the port the edge serves it on.";
            };
            records = mkOption {
              type = types.listOf record;
              default = [ ];
              description = "The DNS records the hostname carries.";
            };
          };
        }
      );
      default = { };
      description = "The hostnames the host serves, or states records of.";
    };

    buckets = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            options = {
              vendor = mkOption {
                type = types.str;
                example = "google-cloud";
                description = "The vendor whose provider makes the bucket: a directory of `accounts/`.";
              };
              account = mkOption {
                type = types.str;
                example = "acme";
                description = "The account of the vendor it is made in: `accounts/<vendor>/<account>.toml`.";
              };
              directory = mkOption {
                type = types.str;
                readOnly = true;
                default = "${directory}/buckets/${name}";
                defaultText = lib.literalExpression ''"/run/secrets/buckets/<name>"'';
                description = "Where `secrets` places the bucket's access: `environment`, `url`, the vendor's files, and `token`.";
              };
            };
          }
        )
      );
      default = { };
      example = {
        backup = {
          vendor = "google-cloud";
          account = "acme";
        };
      };
      description = "The buckets the host's services write, by name.";
    };

    secrets = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, config, ... }:
          {
            options = {
              owner = mkOption {
                type = types.nullOr types.str;
                default = null;
                example = "alice";
                description = "The user who reads the file: `users/<owner>/secrets/<name>.secret`, or else a part's; null for a part's, which a unit reads.";
              };
              path = mkOption {
                type = types.str;
                readOnly = true;
                default = lib.concatStringsSep "/" (
                  [ directory ] ++ lib.optional (config.owner != null) config.owner ++ [ name ]
                );
                defaultText = lib.literalExpression ''"/run/secrets/[<owner>/]<name>"'';
                description = "Where the file is placed, root's, and its owner's to read where it has one.";
              };
              restartUnits = mkOption {
                type = types.listOf types.str;
                default = [ ];
                example = [ "mail.service" ];
                description = "The units restarted, or started where they do not run, each time the file is written: systemd units on NixOS, the names of daemons of `launchd.daemons` on a Mac.";
              };
            };
          }
        )
      );
      default = { };
      example = {
        resend-key.restartUnits = [ "mail.service" ];
        git-token.owner = "alice";
      };
      description = "The sealed files the host reads, by name.";
    };

    secretsDirectory = mkOption {
      type = types.str;
      readOnly = true;
      default = lib.head (
        lib.attrNames (lib.importTOML ../../components/secrets/component.toml).grants.filesystem
      );
      defaultText = lib.literalExpression ''"/run/secrets"'';
      description = "The directory the `secrets` component places each file of `locket.secrets` in: the one directory its grant names.";
    };

    secretOwners = mkOption {
      type = types.listOf types.str;
      readOnly = true;
      default = lib.unique (
        lib.filter (owner: owner != null) (
          lib.mapAttrsToList (_: secret: secret.owner) config.locket.secrets
        )
      );
      defaultText = lib.literalMD "each `owner` of `locket.secrets`";
      description = "The users who own a file of `locket.secrets`, each of whose files is in the directory of its name below `locket.secretsDirectory`.";
    };
  };

  config = {
    assertions =
      map (owner: {
        assertion = lib.elem owner config.locket.users;
        message = "a secret of `locket.secrets` is owned by `${owner}`, who is no user of the host";
      }) owners
      ++ map (owner: {
        assertion = !(config.locket.secrets ? ${owner}) || config.locket.secrets.${owner}.owner != null;
        message = "secret `${owner}` of `locket.secrets` is named as the user `${owner}`, whose secrets are at `${directory}/${owner}`";
      }) owners;

    environment.etc = lib.mkIf (config.locket.name != null) {
      "locket/host.toml".source = (pkgs.formats.toml { }).generate "host.toml" (
        {
          locket = config.locket.name;
          host = config.networking.hostName;
        }
        // lib.optionalAttrs (config.locket.relay != null) { inherit (config.locket) relay; }
      );
    };
  };
}
