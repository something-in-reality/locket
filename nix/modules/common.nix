# The options of a host of either class, which nixos.nix and darwin.nix import: `services.locket`,
# the kernel's service, and `locket.*`, through which a module tells locket what it serves,
# reaches, reads and writes. Each option's description is its reference (`nix build .#options`).
# lib.outputs sets `services.locket.enable` and the options the locket's file configures. A system
# of a locket installs its host file at /etc/locket/host.toml.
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

  # The files of `locket.secrets` whose writing restarts units, by name.
  restarting = lib.filterAttrs (_: secret: secret.restartUnits != [ ]) config.locket.secrets;

  # The hostnames of `locket.serve` whose certificate's writing restarts units, by hostname.
  certified = lib.filterAttrs (_: served: served.certificate.restartUnits != [ ]) config.locket.serve;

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
                description = "The vendor whose provider creates the bucket, of `accounts`.";
              };
              account = mkOption {
                type = types.str;
                example = "acme";
                description = "The account of the vendor it is created in, of `accounts.<vendor>`.";
              };
              directory = mkOption {
                type = types.str;
                readOnly = true;
                default = "${directory}/buckets/${name}";
                defaultText = lib.literalExpression ''"/run/secrets/buckets/<name>"'';
                description = "Where `nixos` or `nix-darwin` places the bucket's access: `environment`, `url`, the vendor's files, and `token`.";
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

    derivedSecrets = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, config, ... }:
          {
            options = {
              owner = mkOption {
                type = types.nullOr types.str;
                default = null;
                example = "alice";
                description = "The user who reads the file; null for a file a unit reads.";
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
        rustic-password = { };
      };
      description = "The secrets the host reads that no person chooses, by name. The command derives each from the locket's key, the host's name and the secret's name, as 64 hexadecimal digits, and seals it among the host's files, which `nixos` or `nix-darwin` places; `locket key secret <host> <name>` prints it. A name is either sealed (`locket.secrets`) or derived.";
    };

    secretsDirectory = mkOption {
      type = types.str;
      readOnly = true;
      default = "/run/secrets";
      description = "The directory `nixos` or `nix-darwin` places each file of `locket.secrets` in.";
    };

    restarts = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            path = mkOption {
              type = types.str;
              description = "The file.";
            };
            units = mkOption {
              type = types.listOf types.str;
              description = "The units its writing restarts.";
            };
            read = mkOption {
              type = types.str;
              description = "What the file is, as the restart's description names it.";
            };
          };
        }
      );
      readOnly = true;
      internal = true;
      default =
        lib.mapAttrs' (
          name: secret:
          lib.nameValuePair "locket-secret-${name}" {
            inherit (secret) path;
            units = secret.restartUnits;
            read = "the sealed file ${name}";
          }
        ) restarting
        // lib.mapAttrs' (
          name: served:
          lib.nameValuePair "locket-certificate-${name}" {
            path = served.certificate.chain;
            units = served.certificate.restartUnits;
            read = "the certificate of ${name}";
          }
        ) certified;
      description = "Each file whose writing restarts units, by the name of the restart: a sealed file of `locket.secrets` or the certificate of a hostname of `locket.serve` with `restartUnits`.";
    };

    secretOwners = mkOption {
      type = types.listOf types.str;
      readOnly = true;
      default = lib.unique (
        lib.filter (owner: owner != null) (
          lib.mapAttrsToList (_: secret: secret.owner) (config.locket.secrets // config.locket.derivedSecrets)
        )
      );
      defaultText = lib.literalMD "each `owner` of `locket.secrets` and `locket.derivedSecrets`";
      description = "The users who own a file of `locket.secrets` or `locket.derivedSecrets`, each of whose files is in the directory of its name below `locket.secretsDirectory`.";
    };
  };

  config = lib.mkIf config.services.locket.enable {
    assertions =
      map (owner: {
        assertion = lib.elem owner config.locket.users;
        message = "a secret of `locket.secrets` or `locket.derivedSecrets` is owned by `${owner}`, who is no user of the host";
      }) owners
      ++
        lib.concatMap
          (
            option:
            map (owner: {
              assertion = !(config.locket.${option} ? ${owner}) || config.locket.${option}.${owner}.owner != null;
              message = "secret `${owner}` of `locket.${option}` is named as the user `${owner}`, whose secrets are at `${directory}/${owner}`";
            }) owners
          )
          [
            "secrets"
            "derivedSecrets"
          ]
      ++ map (name: {
        assertion = !(config.locket.secrets ? ${name});
        message = "secret `${name}` is in both `locket.secrets` and `locket.derivedSecrets`";
      }) (lib.attrNames config.locket.derivedSecrets);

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
