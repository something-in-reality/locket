# A host of the locket, `hosts.<host>`.
{
  config,
  lib,
  platforms,
  ...
}:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) part user vendors;
in
{
  options = {
    platform = mkOption {
      type = types.enum platforms;
      example = "aarch64-linux";
      description = "The nix system the host runs.";
    };

    machine = mkOption {
      type = types.nullOr (
        types.attrTag (
          vendors "machine"
          // {
            hypervisor = mkOption {
              type = types.submodule ./guest.nix;
              description = "A guest of a Mac of the locket: the Mac's configuration, which the Mac's hypervisor makes and runs.";
            };
          }
        )
      );
      default = null;
      description = "The vendor whose provider creates the host's machine, with that vendor's options, or `hypervisor`, a guest of a Mac; null for a machine a person installs.";
    };

    roles = mkOption {
      type = types.listOf (
        types.enum [
          "database"
          "replica"
          "builder"
          "edge"
        ]
      );
      default = [ ];
      example = [ "builder" ];
      description = "The host's roles: `database` is the database's primary, which one host is, `replica` a follower that keeps a copy of it, never blocks a write, and can be made the primary in its place, `builder` builds the platforms of `builds` (the first by name, where a platform has several builders), `edge` is reachable from the internet and serves the hostnames.";
    };

    builds = mkOption {
      type = types.listOf (types.enum platforms);
      default = [ config.platform ];
      defaultText = lib.literalExpression "[ platform ]";
      example = [
        "aarch64-darwin"
        "aarch64-linux"
      ];
      description = "The platforms the host builds where it has the role `builder`: its own, and any other whose builds nix's remote builders perform for it, as a Mac's `nix.linux-builder` does.";
    };

    modules = mkOption {
      type = types.listOf part;
      default = [ ];
      example = [
        "base"
        "mail/server"
      ];
      description = "The parts of `modules/` the host's system is composed of: each part of `<module>`, or the part `<module>/<part>`.";
    };

    users = mkOption {
      type = types.listOf user;
      default = [ ];
      example = [ "alice" ];
      description = "The host's users, each `users/<user>/`.";
    };
  };
}
