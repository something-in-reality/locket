# A host of the locket, `hosts.<host>`.
{ lib, platforms, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) part user;

  # One vendor's options of `kind`, each vendor's as `components/<vendor>/<kind>.nix` declares them.
  vendor =
    kind:
    types.attrTag (
      lib.mapAttrs
        (
          vendor: _:
          mkOption {
            type = types.submodule (../../components + "/${vendor}/${kind}.nix");
            description = "A ${kind} of `${vendor}`, which its provider creates.";
          }
        )
        (
          lib.filterAttrs (vendor: _: builtins.pathExists (../../components + "/${vendor}/${kind}.nix")) (
            builtins.readDir ../../components
          )
        )
    );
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
          "log"
          "object"
          "builder"
          "edge"
        ]
      );
      default = [ ];
      example = [ "builder" ];
      description = "The host's roles: `log` keeps the log, `object` the objects it names, `builder` builds for its platform (the first by name, where a platform has several), `edge` is reachable from the internet and serves the hostnames.";
    };

    objects = mkOption {
      type = types.nullOr (vendor "bucket");
      default = null;
      description = "The bucket a host with the role `object` keeps the objects in; null for its disk.";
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
