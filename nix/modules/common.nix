# What a host of either class states to locket, which nixos.nix and darwin.nix import.
#
# lib.outputs sets, as the locket's file states them: `locket.roles`, `locket.users`, `locket.name`
# and `locket.relay`. A system of no locket, as the base image, has no role, no user, no name and
# no relay. A system of a locket installs its membership at /etc/locket/membership.toml: the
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
#   unit reads it by its own `LoadCredential=` (nixos.nix), a Mac's daemon by naming the path in
#   its `WatchPaths` (darwin.nix), and either is restarted each time it changes.
# - `locket.port`: the UDP port the host's endpoint binds.
# - `locket.buckets.<name>`: a bucket of a vendor's account the host's services write, made by the
#   provider of `accounts/<vendor>/<account>.toml`, whose one writer is `secrets` on the host. The
#   `secrets` component places at `locket.buckets.<name>.directory` the vendor's credential, its
#   `environment` (`KEY=value` lines, which a unit reads by `EnvironmentFile=`) and `url`, and a
#   token it keeps fresh, which the vendor's exchange takes in place of a stored key.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  # The directory the `secrets` component writes the host's opened settings into.
  directory = "/run/secrets";

  owners = lib.unique (
    lib.filter (owner: owner != null) (
      lib.mapAttrsToList (_: secret: secret.owner) config.locket.secrets
    )
  );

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
              type = types.attrsOf types.port;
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
            };
          }
        )
      );
      default = { };
      example = {
        resend-key = { };
        git-token.owner = "alice";
      };
      description = "The sealed files the host reads, by name.";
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
      "locket/membership.toml".source = (pkgs.formats.toml { }).generate "membership.toml" (
        {
          locket = config.locket.name;
          host = config.networking.hostName;
        }
        // lib.optionalAttrs (config.locket.relay != null) { inherit (config.locket) relay; }
      );
    };
  };
}
