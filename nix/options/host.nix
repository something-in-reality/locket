# A host of the locket, `hosts.<host>`: its file `hosts/<host>.nix`.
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
      example = {
        hypervisor = {
          host = "laptop";
          memory = "12GiB";
          disk = "100GiB";
        };
      };
      description = "What makes the host's machine, by vendor, with that vendor's options: a cloud, or the hypervisor of a Mac of the locket; null for a machine a person installs.";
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
      description = "The host's users. A user's configuration of their own, if they have one, is `users/<user>/`. A host with none has nobody who acts from it.";
    };
  };
}
