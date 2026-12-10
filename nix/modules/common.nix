# What a host of either class states to locket, which nixos.nix and darwin.nix each import.
#
# As the locket's file states the host, which lib.outputs sets: `locket.roles` and `locket.users`;
# and as it states the locket, `locket.name` and `locket.relay`. A system of no locket, as the base
# image, states neither name nor relay and has no role and no user.
#
# Installed: the host's membership of its locket, `locket.membership`, at
# /etc/locket/membership.toml, which the `locket` command reads on a machine that holds none of the
# locket's files.
#
# Set by a module: `locket.hostnames`, the hostnames of the host the edge serves, each by
# forwarding the ports one module states to ports of the host, and the DNS records any module
# states of a hostname; and `locket.secrets` (secrets.nix).
#
# Read by the command, through lib.outputs' `locket`: `locket.hostnames`, and
# `locket.requirements`: `firewall`, the ports the host's vendor's firewall admits, which
# lib.outputs and the relay's module state and a NixOS host's firewall admits (nixos.nix); and
# `secrets` (secrets.nix).
#
# `locket.port`: the UDP port the host's endpoint binds, which the kernel's service passes to
# `locket-kernel --port`, and which the edge's firewall admits.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  # The ports of a hostname, each port of the host by the port the edge serves, a number written
  # as an attribute's name, stated by one module.
  forwarded = types.unique { message = "A hostname is served by the ports of one module."; } (
    types.addCheck (types.attrsOf types.port) (
      ports:
      lib.all (port: builtins.match "[1-9][0-9]{0,4}" port != null && lib.toInt port <= 65535) (
        lib.attrNames ports
      )
    )
    // {
      description = "attribute set of ports, each by a port written as its name";
    }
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
  imports = [ ./secrets.nix ];

  options.locket = {
    port = mkOption {
      type = types.port;
      readOnly = true;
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
      description = "The host's users, as the locket's file states them, each `users/<user>/`; lib.outputs makes each an account of the host's class.";
    };

    name = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The locket's name, as its file states it: `[locket] name`, or the stem of a chain's file; null for a system of no locket.";
    };

    relay = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The DNS name the locket's relay is served at, as the locket's file states it; null for none. An edge runs the relay (relay.nix).";
    };

    membership = mkOption {
      type = types.attrsOf types.str;
      readOnly = true;
      default = {
        locket = config.locket.name;
        host = config.networking.hostName;
      }
      // lib.optionalAttrs (config.locket.relay != null) { inherit (config.locket) relay; };
      defaultText = lib.literalExpression "{ locket; host; relay?; }";
      description = "The host's membership of its locket, the public half of its credential: `locket`, the locket's name; `host`, the host's; and `relay`, the DNS name the locket's relay is served at, where it states one. The system installs it at /etc/locket/membership.toml.";
    };

    hostnames = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            ports = mkOption {
              type = forwarded;
              default = { };
              example = {
                "443" = 10443;
              };
              description = "Each port the edge serves the hostname on, by its number, forwarded to the port of the host it holds. A hostname with ports is served, by one module's; one with none has no address.";
            };
            records = mkOption {
              type = types.listOf record;
              default = [ ];
              description = "The DNS records the hostname carries, from each module that states them.";
            };
          };
        }
      );
      default = { };
      example = {
        "mail.example.org" = {
          ports = {
            "25" = 10025;
            "993" = 10993;
          };
          records = [
            {
              type = "MX";
              value = "10 mail.example.org";
            }
          ];
        };
      };
      description = "The host's hostnames, by hostname: each port the edge forwards to a port of the host, and the DNS records the hostname carries.";
    };

    requirements.firewall = mkOption {
      type = types.attrsOf (types.listOf types.port);
      internal = true;
      default = {
        tcp = [ ];
        udp = [ ];
      };
      apply = lib.mapAttrs (_: ports: lib.sort lib.lessThan (lib.unique ports));
      description = "The ports the host's vendor's firewall admits from the internet, `tcp` and `udp`, each once and in order: on the edge, HTTP, HTTPS, each port of every host's `locket.hostnames` and the endpoint's UDP port, as lib.outputs states them, and, where the locket states a relay, its QUIC address discovery's, as relay.nix states it; on any other host, none.";
    };
  };

  config = lib.mkIf (config.locket.name != null) {
    environment.etc."locket/membership.toml".source =
      (pkgs.formats.toml { }).generate "membership.toml"
        config.locket.membership;
  };
}
