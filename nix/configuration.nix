# options.locket: the host's configuration, which build writes and compose reads with
# builtins.fromTOML, as one submodule option of read-only options: compose's definition is the
# one definition of each, and every module reads them; nixos/secrets.nix adds `secrets`, which
# modules set. This module declares the options both classes hold,
# among them `process`, what the host's process reads, which each class's locket.nix writes as
# its `--config`, whose fields beyond the managed files' owners and paths are
# protocol::process::Process's; nixos/configuration.nix and darwin/configuration.nix add each
# class's own. Its name is the hostname, its platform nixpkgs.hostPlatform, and its membership
# /etc/locket/membership.toml, which locket's reach commands read. services.locket.package is the
# locket the host carries, by default the one that evaluated it.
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
in
{
  options.locket = mkOption {
    type = types.submodule {
      options = lib.mapAttrs (_: import ./configured.nix) {
        name = mkOption {
          type = types.nullOr types.str;
          description = "The host's name; null on the base system, which composes no host.";
        };
        class = mkOption {
          type = types.enum [
            "nixos"
            "darwin"
          ];
          description = "The module system's name for the modules the host's system evaluates.";
        };
        platform = mkOption {
          type = types.str;
          description = "The platform the system builds for.";
        };
        files-directory = mkOption {
          type = types.str;
          description = "The name of the directories, at any depth of an import, that hold managed files rather than module source.";
        };
        secrets-directory = mkOption {
          type = types.str;
          description = "The name of the directories, at any depth of a module, that hold its named secrets rather than module source.";
        };
        modules = mkOption {
          type = types.listOf types.str;
          description = "The declaration-relative paths of the modules the host's imports hold, in import order.";
        };
        users = mkOption {
          type = types.listOf types.str;
          description = "The users the host carries.";
        };
        files = mkOption {
          type = types.listOf (
            types.submodule {
              options = {
                owner = mkOption {
                  type = types.str;
                  description = "The user that owns the file.";
                };
                path = mkOption {
                  type = types.str;
                  description = "The file's path below its owner's home.";
                };
                source = mkOption {
                  type = types.str;
                  description = "The declaration-relative path of the file's source.";
                };
              };
            }
          );
          description = "The managed files that link to their store copies.";
        };
        process = mkOption {
          type = types.submodule {
            freeformType = types.attrsOf types.anything;
            options.files = mkOption {
              type = types.listOf (
                types.submodule {
                  freeformType = types.attrsOf types.anything;
                  options = {
                    owner = mkOption {
                      type = types.str;
                      description = "The user that owns the secret.";
                    };
                    path = mkOption {
                      type = types.str;
                      description = "The secret's path below its owner's home.";
                    };
                  };
                }
              );
              description = "The managed files that hold a secret, which the process opens.";
            };
          };
          description = "What the host's process reads: its users, its managed files that hold a secret, its named secrets and its roles.";
        };
        membership = mkOption {
          type = types.nullOr (types.attrsOf types.anything);
          description = "The cluster the host belongs to, its name and its identity, as declaration::Membership reads it; null on the base system.";
        };
      };
    };
    description = "The host's configuration, as build writes it.";
  };

  options.services.locket.package = mkOption {
    type = types.package;
    default = self.packages.${pkgs.stdenv.hostPlatform.system}.locket;
    defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket";
    description = "The locket package the host carries and runs.";
  };

  config = {
    nixpkgs.hostPlatform = cfg.platform;
    networking.hostName = lib.mkIf (cfg.name != null) cfg.name;
    environment.systemPackages = [ config.services.locket.package ];
    environment.etc."locket/membership.toml" = lib.mkIf (cfg.membership != null) {
      source = (pkgs.formats.toml { }).generate "membership.toml" cfg.membership;
    };
  };
}
