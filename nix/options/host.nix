# A host of the locket, `hosts.<host>`.
{ lib, platforms, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) part user vendor;
in
{
  options = {
    platform = mkOption {
      type = types.enum platforms;
      example = "aarch64-linux";
      description = "The nix system the host runs.";
    };

    machine = mkOption {
      type = types.nullOr (vendor "machine");
      default = null;
      description = "The vendor whose provider creates the host's machine, with that vendor's options; null for a machine a person installs.";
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
      description = "The host's roles: `database` is a voter of the database, `replica` keeps a full copy of it that never blocks a write, `builder` builds for its platform (the first by name, where a platform has several), `edge` is reachable from the internet and serves the hostnames.";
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
