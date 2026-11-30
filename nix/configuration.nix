# options.belmont: the host's configuration, which build writes and compose reads with
# builtins.fromTOML, as the options both classes declare; nixos/configuration.nix and
# darwin/configuration.nix declare each class's own. Its name is the hostname, its platform
# nixpkgs.hostPlatform, and every host carries the belmont that evaluated it.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.belmont;
in
{
  options.belmont = {
    name = mkOption {
      type = types.nullOr types.str;
      default = null;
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
    home = mkOption {
      type = types.str;
      description = "The name of the directories, at any depth of an import, that hold managed files rather than module source.";
    };
    modules = mkOption {
      type = types.listOf types.str;
      description = "The infra-relative paths of the modules the host's imports hold, in import order.";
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
              description = "The infra-relative path of the file's source.";
            };
          };
        }
      );
      description = "The managed files that link to their store copies.";
    };
  };

  config = {
    nixpkgs.hostPlatform = cfg.platform;
    nixpkgs.overlays = [ self.overlays.default ];
    networking.hostName = lib.mkIf (cfg.name != null) cfg.name;
    environment.systemPackages = [ pkgs.belmont ];
  };
}
