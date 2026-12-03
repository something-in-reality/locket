# options.locket: the host's configuration, which build writes and compose reads with
# builtins.fromTOML, as one submodule option of read-only options: one definition of each,
# compose's or one module's, and every module reads them. This module declares the options both
# classes hold, among them `process`, what the host's process reads, protocol::process::Process,
# which nixos/secrets.nix and darwin/locket.nix compose and each class's locket.nix writes as its
# `--config`; and `requirements`, what the host requires of the locket, as build::Requirements
# reads it, `secrets` defined here and on NixOS `accounts` by nixos/accounts.nix.
# nixos/configuration.nix and darwin/configuration.nix add each class's own. Beside them it declares `secrets`, which modules set: the secrets the host's users
# read. Its name is the hostname, its platform nixpkgs.hostPlatform, and its membership
# /etc/locket/membership.toml, which locket's reach commands read. services.locket.package is
# the locket the host carries, by default the one that evaluated it. The system's ssh client
# configuration includes each user's `~/.ssh/locket/<locket>/config`, which `locket ssh` writes,
# so plain `ssh <host>` reaches a locket's host as `locket ssh` does.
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
  options.locket = mkOption {
    type = types.submodule {
      options =
        lib.mapAttrs (_: configured) {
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
            description = "The managed files, each linked to its store copy.";
          };
          readable = mkOption {
            type = types.attrsOf types.anything;
            description = "Every secret the host may read, each rekeyed for it, as declaration::Readable writes them: `services`, each own secret of the modules the host lists by name, and `users`, by user, each user's own secrets and those modules', the user's first. Each class's secrets module adds those the host's configuration names to `process`.";
          };
          process = mkOption {
            type = types.attrsOf types.anything;
            description = "What the host's process reads: its users, the secrets the host reads, each rekeyed for it, and its roles.";
          };
          membership = mkOption {
            type = types.nullOr (types.attrsOf types.anything);
            description = "The locket the host belongs to, its name and its identity, as declaration::Membership reads it; null on the base system.";
          };
        }
        // {
          requirements = mkOption {
            type = types.submodule {
              options.secrets = configured (mkOption {
                type = types.attrsOf types.anything;
                description = "The secrets the host's process opens, and the names locket.secrets gives its users.";
              });
            };
            internal = true;
            description = "What the host requires of the locket: `secrets`, and on NixOS `accounts`.";
          };
          secrets = mkOption {
            type = types.attrsOf (
              types.coercedTo (types.enum [ true ]) (_: { }) (
                types.submodule {
                  options.path = mkOption {
                    type = types.nullOr relative;
                    default = null;
                    description = "The path below each reading user's home the secret is also linked at: relative, of plain components, and claimed by no `home/` file or other secret.";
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
              The secrets the host's users read, by name, `true` or `{ path = "<path>"; }`. Each
              user `locket.users` lists reads their own `users/<user>/secrets/<name>.secret`, or
              else the listed modules' `modules/<module>/<part>/secrets/<name>.secret`, at
              `/run/locket/<user>/<name>`, readable by that user alone, and with a path also
              linked there from that path below their home. A user with neither file reads
              nothing by the name, which `locket diff` notes. Definitions from several modules
              merge.

              A service reads a secret through `systemd.services.<name>.secrets` instead. On a Mac
              the host's process opens the secrets as `system.primaryUser`, the one user that reads
              them and whose home holds their links.
            '';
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
    locket.requirements.secrets = {
      opened = cfg.process.secrets;
      named = lib.attrNames cfg.secrets;
    };
    nixpkgs.hostPlatform = cfg.platform;
    networking.hostName = lib.mkIf (cfg.name != null) cfg.name;
    environment.systemPackages = [ config.services.locket.package ];
    # First, so no `Host` or `Match` block of another module's holds it.
    programs.ssh.extraConfig = lib.mkBefore "Include %d/.ssh/locket/*/config";
    environment.etc."locket/membership.toml" = lib.mkIf (cfg.membership != null) {
      source = (pkgs.formats.toml { }).generate "membership.toml" cfg.membership;
    };
  };
}
