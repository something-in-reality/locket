# The module of a host of a locket's files, of the class `class`, which lib.outputs gives every
# host beside locket's module of its class and its parts.
#
# Read-only, as the locket's file states the host: `locket.roles` and `locket.users`; and as it
# states the locket, `locket.name` and `locket.relay`.
#
# Installed: the host's membership of its locket, `locket.membership`, at
# /etc/locket/membership.toml, which the `locket` command reads on a machine that holds none of the
# locket's files.
#
# Set by a module: `locket.network`, the names of the host the edge serves, each by forwarding the
# ports one module states to ports of the host, and the DNS records any module states of a name;
# `locket.secrets` (secrets.nix); and on NixOS `locket.persistence` (persistence.nix).
#
# Read by `deploy`: `locket.requirements`, what the host asks of locket: `network`, each name with
# its ports and records; `firewall`, the ports its vendor's firewall admits, which lib.outputs and
# the relay's module state and a NixOS host's firewall admits; and `secrets` (secrets.nix).
{ class }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  # The ports of a name, each port of the host by the port the edge serves, a number written as
  # an attribute's name, stated by one module.
  forwarded = types.unique { message = "A name is served by the ports of one module."; } (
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
  imports = [ (import ./secrets.nix { inherit class; }) ];

  options.locket = {
    roles = mkOption {
      type = types.listOf (
        types.enum [
          "store"
          "builder"
          "edge"
        ]
      );
      readOnly = true;
      description = "The host's roles, as the locket's file states them: `store` keeps the log and the blobs it names, `builder` realises the derivations of its platform, `edge` is reachable from the internet.";
    };

    users = mkOption {
      type = types.listOf types.str;
      readOnly = true;
      description = "The host's users, as the locket's file states them, each `users/<user>/` of the locket's directory.";
    };

    name = mkOption {
      type = types.str;
      readOnly = true;
      description = "The locket's name, as its file states it: `[locket] name`, or the stem of a chain's file.";
    };

    relay = mkOption {
      type = types.nullOr types.str;
      readOnly = true;
      description = "The DNS name the locket's relay is served at, as the locket's file states it; null for none. An edge runs the relay (relay.nix).";
    };

    membership = mkOption {
      type = types.attrsOf types.str;
      readOnly = true;
      description = "The host's membership of its locket, the public half of its credential: `locket`, the locket's name; `host`, the host's; and `relay`, the DNS name the locket's relay is served at, where it states one. The system installs it at /etc/locket/membership.toml.";
    };

    network = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            ports = mkOption {
              type = forwarded;
              default = { };
              example = {
                "443" = 10443;
              };
              description = "Each port the edge serves the name on, by its number, forwarded to the port of the host it holds. A name with ports is served, by one module's; a name with none has no address.";
            };
            records = mkOption {
              type = types.listOf record;
              default = [ ];
              description = "The DNS records the name carries, from each module that states them.";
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
      description = "The host's names, by name: each port the edge forwards to a port of the host, and the DNS records the name carries.";
    };

    requirements.network = mkOption {
      type = types.attrsOf types.anything;
      readOnly = true;
      internal = true;
      default = lib.mapAttrs (_: network: {
        inherit (network) ports;
        records = map (record: { inherit (record) type value; }) network.records;
      }) config.locket.network;
      description = "The host's names, as `deploy` reads them: each with its ports and records.";
    };

    requirements.firewall = mkOption {
      type = types.attrsOf (types.listOf types.port);
      internal = true;
      apply = lib.mapAttrs (_: ports: lib.sort lib.lessThan (lib.unique ports));
      description = "The ports the host's vendor's firewall admits from the internet, `tcp` and `udp`, each once and in order: on the edge, HTTP, HTTPS, each port of every host's `locket.network` and the endpoint's UDP port, as lib.outputs states them, and, where the locket states a relay, its QUIC address discovery's, as relay.nix states it; on any other host, none.";
    };
  };

  config = lib.mkMerge [
    {
      locket.membership = {
        locket = config.locket.name;
        host = config.networking.hostName;
      }
      // lib.optionalAttrs (config.locket.relay != null) { inherit (config.locket) relay; };
      environment.etc."locket/membership.toml".source =
        (pkgs.formats.toml { }).generate "membership.toml"
          config.locket.membership;
    }
    (lib.optionalAttrs (class == "nixos") {
      networking.firewall = {
        allowedTCPPorts = config.locket.requirements.firewall.tcp;
        allowedUDPPorts = config.locket.requirements.firewall.udp;
      };
    })
  ];
}
