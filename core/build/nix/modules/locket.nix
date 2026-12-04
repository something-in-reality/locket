# The options of every host, of both classes. Under `locket`, read-only, the host's configuration
# as `build` writes it (configured.nix): one definition, compose's, which every module reads. Beside
# them what modules set: `units`, each a unit, a systemd service that joins the locket under its
# own key and grant; `ingress`, what the host offers through the locket's edge, and `controller`,
# set by the module that implements every host's ingress, as a Kubernetes ingress controller does;
# `secrets`, the secrets the host's users read; and requires.nix's. Its name is the hostname, its
# system nixpkgs.hostPlatform, and its membership /etc/locket/membership.toml. `roles.store` names
# the store hosts, so a part tells whether its host is one: `lib.elem config.locket.name
# config.locket.roles.store`.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  configured = import ./configured.nix;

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
in
{
  imports = [ ./requires.nix ];

  options.locket =
    lib.mapAttrs (_: configured) {
      name = mkOption {
        type = types.nullOr types.str;
        description = "The host's name; null on the base system, which composes no host.";
      };
      system = mkOption {
        type = types.str;
        description = "The host's platform.";
      };
      port = mkOption {
        type = types.port;
        description = "The UDP port the host's endpoint binds, `net::PORT`.";
      };
      state-version = mkOption {
        type = types.either types.str types.ints.positive;
        description = "The state version of the host's class, as `[locket] state-version` states it.";
      };
      modules = mkOption {
        type = types.listOf types.str;
        description = "The declaration-relative paths of the parts the host takes, in import order.";
      };
      users = mkOption {
        type = types.listOf types.str;
        description = "The users the host carries.";
      };
      files = mkOption {
        type = types.listOf (types.attrsOf types.str);
        description = "The managed files, each `{ owner; path; source; }`, linked to its store copy.";
      };
      readable = mkOption {
        type = types.attrsOf types.anything;
        description = "Every secret the host may read, each rekeyed for it, as declaration::Readable writes them: `services`, by name, and `users`, by user and name. The class's secrets module opens those the host's configuration names.";
      };
      roles = mkOption {
        type = types.submodule {
          options.store = mkOption {
            type = types.listOf types.str;
            description = "The store hosts' names, as `[roles] store` states them, the first holding the log; empty on the base system.";
          };
        };
        description = "The locket's roles, the same on every host.";
      };
      membership = mkOption {
        type = types.nullOr (types.attrsOf types.anything);
        description = "The locket the host belongs to, as declaration::Membership reads it; null on the base system.";
      };
      machine = mkOption {
        type = types.nullOr (types.attrsOf (types.attrsOf types.anything));
        description = "Where its driver makes the host, `{ <kind> = { .. }; }` as its `machine` states it, the grammar the kind's; null for a machine that exists. A module of the kind reads it.";
      };
    }
    // {
      units = mkOption {
        type = types.attrsOf (
          types.submodule {
            options = {
              service = mkOption {
                type = types.str;
                description = "The systemd service the unit is, which takes its `Credential<Unit>` as the credential `locket`.";
              };
              append = mkOption {
                type = types.listOf types.str;
                default = [ ];
                example = [ "notes" ];
                description = "The prefixes the unit appends to and tags blobs under, each names joined by `/`; no other unit is granted one of them.";
              };
              read = mkOption {
                type = types.listOf types.str;
                default = [ ];
                description = "The prefixes the unit reads beside those.";
              };
              serves = mkOption {
                type = types.listOf types.str;
                default = [ ];
                example = [ "locket/http/1" ];
                description = "The ALPNs the unit's endpoint serves to the locket's principals.";
              };
            };
          }
        );
        default = { };
        description = "The host's units, by name: each a systemd service that joins the locket under its own key, derived from the host's, and its grant.";
      };

      ingress = {
        http = mkOption {
          type = types.attrsOf (
            types.submodule {
              options.unit = mkOption {
                type = types.str;
                description = "The unit of this host that answers the name on `locket/http/1`.";
              };
            }
          );
          default = { };
          example = {
            "www.example.com".unit = "web";
          };
          description = "The names the locket's edge takes HTTPS for, each to a unit of this host.";
        };
        tcp = mkOption {
          type = types.listOf (
            types.submodule {
              options = {
                name = mkOption {
                  type = types.str;
                  description = "The DNS name the port is reached at.";
                };
                port = mkOption {
                  type = types.port;
                  description = "The public port.";
                };
                local = mkOption {
                  type = types.port;
                  description = "The port of this host's loopback it reaches.";
                };
                implicit-tls = mkOption {
                  type = types.bool;
                  default = false;
                  description = "Whether the service speaks TLS from the first byte, so the edge routes by the name in its ClientHello.";
                };
                proxy-protocol = mkOption {
                  type = types.bool;
                  default = true;
                  description = "Whether the service reads the PROXY protocol version 2 header each connection opens with, which names the client; without it the service reads the client's bytes alone.";
                };
              };
            }
          );
          default = [ ];
          description = "The public ports the locket's edge forwards to ports of this host's loopback.";
        };
        controller = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "The module that implements every host's ingress on this host, set by that module; an ingress is refused while no host of the locket has one.";
        };
      };

      secrets = mkOption {
        type = types.attrsOf (
          types.coercedTo (types.enum [ true ]) (_: { }) (
            types.submodule {
              options.path = mkOption {
                type = types.nullOr relative;
                default = null;
                description = "The path below each reading user's home the secret is also linked at.";
              };
            }
          )
        );
        default = { };
        example = {
          git-token = true;
          docker.path = ".docker/config.json";
        };
        description = ''
          The secrets the host's users read, by name, `true` or `{ path = "<path>"; }`. Each user
          `locket.users` lists reads their own `users/<user>/secrets/<name>.secret`, or else the
          listed modules' `modules/<module>/<part>/secrets/<name>.secret`, readable by that user
          alone, and with a path also linked there from that path below their home.
        '';
      };

      opened = mkOption {
        type = types.attrsOf types.anything;
        internal = true;
        description = "The secrets the host opens, as the class's secrets module states them: `services`, by name, `users`, by user and name, and `units`, each unit's credential.";
      };
    };

  options.services.locket.package = mkOption {
    type = types.package;
    default = self.packages.${pkgs.stdenv.hostPlatform.system}.locket-daemon;
    defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-daemon";
    description = "The locket daemon the host runs.";
  };

  config = {
    nixpkgs.hostPlatform = cfg.system;
    networking.hostName = lib.mkIf (cfg.name != null) cfg.name;
    # The store hosts the host's system names, its membership's: the daemon dials them for the log
    # and each unit's credential names them.
    locket.opened.stores = if cfg.membership == null then [ ] else cfg.membership.locket.stores;
    environment.etc."locket/membership.toml" = lib.mkIf (cfg.membership != null) {
      source = (pkgs.formats.toml { }).generate "membership.toml" cfg.membership;
    };
  };
}
