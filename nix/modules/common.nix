# What a host of either class states to locket, which nixos.nix and darwin.nix import.
#
# `services.locket` is the kernel's service: `enable`, the `package` it runs, the UDP `port` its
# endpoint binds, its `credential` and, read-only, its `stateDirectory`, below which `edge` keeps
# the certificates it writes. nixos.nix and darwin.nix set the state directory and the
# credential's default. Nothing below takes effect until `services.locket.enable` is set.
#
# lib.outputs sets `services.locket.enable` and, as the locket's file configures them,
# `locket.roles`, `locket.users`, `locket.name` and `locket.relay`. A system of no locket, as the base image, has no role, no user, no name and
# no relay. A system of a locket installs its host file at /etc/locket/host.toml: the
# locket's name, the host's, and the relay's where the locket states one; the `locket` command
# reads it on a machine that holds none of the locket's files.
#
# A module sets:
#
# - `locket.hostnames.<hostname>`: the DNS records the hostname carries.
# - `locket.serve.<hostname>`: each public port the edges serve the hostname on (`tcp.<port>`), with
#   the port of the host's loopback it is forwarded to, where TLS ends (`terminate` at the edge,
#   `passthrough` routed by the ClientHello's name, or `raw`, read by nothing, for a protocol that
#   starts TLS itself), and whether a PROXY protocol version 2 header comes first. The edge of the
#   host writes the hostname's certificate and key at `certificate.chain` and `certificate.key`,
#   the key first, each time the certificate is renewed, and each unit in
#   `certificate.restartUnits` is restarted when the chain is written (nixos.nix, darwin.nix).
# - `locket.secrets.<name> = { }`: a sealed file the host reads, which the `secrets` component
#   places at `locket.secrets.<name>.path`. With `owner`, the user who reads it: the user's own
#   `users/<owner>/secrets/<name>.secret`, or else a part's of that name; without, a part's. A
#   unit reads it by its own `LoadCredential=`. Each unit in its `restartUnits` is restarted each
#   time the file is written: a systemd unit on NixOS (nixos.nix), a daemon of `launchd.daemons`
#   on a Mac (darwin.nix).
#
# A key of `locket.serve.<hostname>.tcp` that is no port's number is refused by the option's type,
# which names the hostname.
# - `locket.buckets.<name>`: a bucket of a vendor's account the host's services write, made by the
#   provider of `accounts.<vendor>.<account>`, whose one writer is `secrets` on the host. The
#   `secrets` component places at `locket.buckets.<name>.directory` the vendor's credential, its
#   `environment` (`KEY=value` lines, which a unit reads by `EnvironmentFile=`) and `url`, and a
#   token it keeps fresh, which the vendor's exchange takes in place of a stored key.
#
# - `locket.egress.<unit>.to`: each destination, `<host>:<port>`, that the unit reaches through the
#   edge's proxy for host software. The edge writes the unit's token at `locket.egress.<unit>.token`;
#   the unit presents its name and the token to the proxy, which refuses any other unit and any
#   other destination.
#
# It states, read-only, what nixos.nix and darwin.nix read of the sealed files:
# `locket.secretsDirectory`, the one directory the `secrets` component's grant names, and
# `locket.secretOwners`; and `locket.proxy`, the address of the edge's proxy for host software on
# the host's loopback, which a module points its software at to reach the internet through an
# edge.
{ self }:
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

  # The edge's settings, from its `component.toml`.
  edge = (lib.importTOML ../../components/edge/component.toml).settings;

  # `ports`, each of whose keys is a port's number, of the hostname `name`; refused otherwise.
  numbered =
    name: ports:
    let
      unnumbered = lib.filter (
        port: builtins.match "0|[1-9][0-9]*" port == null || !types.port.check (lib.toInt port)
      ) (lib.attrNames ports);
    in
    if unnumbered == [ ] then
      ports
    else
      throw "`locket.serve.\"${name}\".tcp`: expected a port's number, found `${lib.head unnumbered}`";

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
  options.services.locket = {
    enable = lib.mkEnableOption "locket's kernel, `locketd`";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "inputs.locket.packages.\${pkgs.stdenv.hostPlatform.system}.default";
      description = "The package of `locketd`, `locket` and the release's components.";
    };

    port = mkOption {
      type = types.port;
      default = 23566;
      description = "The UDP port the host's endpoint binds.";
    };

    credential = mkOption {
      type = types.externalPath;
      defaultText = lib.literalMD "`/loader/credentials/locket.cred` on the ESP on NixOS, `/Library/Application Support/locket/locket` on a Mac";
      description = "The path of the host's credential, which `locket key credential` writes, or the provider that creates the machine.";
    };

    stateDirectory = mkOption {
      type = types.str;
      readOnly = true;
      description = "The kernel's state directory, which holds each component's own directory.";
    };
  };

  options.locket = {
    roles = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "The host's roles, as its `hosts.<host>.roles` configures them.";
    };

    users = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "The host's users, as its `hosts.<host>.users` configures them, each `users/<user>/`.";
    };

    name = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The locket's name, as its file's `name` configures it.";
    };

    relay = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The hostname the locket's relay is served at, as its file's `relay` configures it.";
    };

    hostnames = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            records = mkOption {
              type = types.listOf record;
              default = [ ];
              description = "The DNS records the hostname carries.";
            };
          };
        }
      );
      default = { };
      description = "The hostnames the host states records of.";
    };

    serve = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            options = {
              tcp = mkOption {
                type = types.attrsOf (
                  types.submodule {
                    options = {
                      port = mkOption {
                        type = types.port;
                        example = 1993;
                        description = "The port of the host's loopback address the connection is forwarded to.";
                      };
                      tls = mkOption {
                        type = types.enum [
                          "terminate"
                          "passthrough"
                          "raw"
                        ];
                        example = "terminate";
                        description = "Where TLS ends: `terminate` at the edge, which forwards the plaintext; `passthrough` at the host's software, the edge choosing it by the ClientHello's server name; `raw` at the host's software, which starts TLS itself (SMTP's or IMAP's `STARTTLS`), the edge reading nothing, the port's only hostname.";
                      };
                      proxy = mkOption {
                        type = types.bool;
                        default = true;
                        description = "Whether the connection begins with a PROXY protocol version 2 header carrying the client's address, and, where the edge ends TLS, its version.";
                      };
                    };
                  }
                );
                apply = numbered name;
                default = { };
                example = {
                  "25" = {
                    port = 25;
                    tls = "raw";
                  };
                  "993" = {
                    port = 1993;
                    tls = "terminate";
                  };
                };
                description = "Each public port the edges serve the hostname on, with how they forward it to the host.";
              };
              certificate = {
                restartUnits = mkOption {
                  type = types.listOf types.str;
                  default = [ ];
                  example = [ "stalwart.service" ];
                  description = "The units restarted, or started where they do not run, each time the hostname's certificate is written: systemd units on NixOS, the names of daemons of `launchd.daemons` on a Mac.";
                };
                chain = mkOption {
                  type = types.str;
                  readOnly = true;
                  default = "${config.services.locket.stateDirectory}/edge/certificates/${name}/chain.pem";
                  defaultText = lib.literalExpression ''"''${config.services.locket.stateDirectory}/edge/certificates/<hostname>/chain.pem"'';
                  description = "The hostname's certificate and its issuers, as PEM, root's, which `edge` writes after the key each time the certificate is renewed.";
                };
                key = mkOption {
                  type = types.str;
                  readOnly = true;
                  default = "${config.services.locket.stateDirectory}/edge/certificates/${name}/key.pem";
                  defaultText = lib.literalExpression ''"''${config.services.locket.stateDirectory}/edge/certificates/<hostname>/key.pem"'';
                  description = "The certificate's private key, PKCS #8 in PEM, root's alone, derived from the locket's key.";
                };
              };
            };
          }
        )
      );
      default = { };
      example = {
        "mail.example.org" = {
          tcp."25" = {
            port = 25;
            tls = "raw";
          };
          tcp."993" = {
            port = 1993;
            tls = "terminate";
          };
          certificate.restartUnits = [ "stalwart.service" ];
        };
      };
      description = "The hostnames the host's modules serve through the edges, by hostname.";
    };

    proxy = mkOption {
      type = types.str;
      readOnly = true;
      default = "127.0.0.1:${edge.proxy}";
      defaultText = lib.literalExpression ''"127.0.0.1:<proxy>"'';
      description = "The address of the edge's proxy for host software, HTTP `CONNECT` and SOCKS5 on the host's loopback, which reaches the internet through an edge for each unit of `egress`.";
    };

    egress = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            options = {
              to = mkOption {
                type = types.listOf types.str;
                example = [
                  "api.github.com:443"
                  "smtp.example.org:587"
                ];
                description = "The destinations the unit reaches through the proxy, each `<host>:<port>`: a DNS name or an IP address, an IPv6 address in brackets. The proxy refuses every other.";
              };
              token = mkOption {
                type = types.str;
                readOnly = true;
                default = "${config.services.locket.stateDirectory}/edge/egress/${name}";
                defaultText = lib.literalExpression ''"''${config.services.locket.stateDirectory}/edge/egress/<unit>"'';
                description = "The unit's token, root's alone, derived from the locket's key, which the unit reads by its own `LoadCredential=`. The unit authenticates to the proxy with its name as the user and the token as the password: SOCKS5's (RFC 1929), or HTTP's `Proxy-Authorization: Basic`.";
              };
            };
          }
        )
      );
      default = { };
      example = {
        stalwart.to = [ "smtp.example.org:587" ];
      };
      description = "The units of the host's software that reach the internet through the edge's proxy, by unit. The proxy refuses a unit not listed here.";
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
                description = "The vendor whose provider makes the bucket, of `accounts`.";
              };
              account = mkOption {
                type = types.str;
                example = "acme";
                description = "The account of the vendor it is made in, of `accounts.<vendor>`.";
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

  config = lib.mkIf config.services.locket.enable {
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
