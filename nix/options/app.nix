# An app of the locket, `apps.<app>`: the flake input of its name, placed on hosts.
{ lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) name hostname;
in
{
  options = {
    hosts = mkOption {
      type = types.listOf name;
      default = [ ];
      example = [ "cloud" ];
      description = "The hosts the app runs on, one instance on each.";
    };

    hostnames = mkOption {
      type = types.listOf hostname;
      default = [ ];
      example = [ "example.org" ];
      description = "The hostnames the app serves.";
    };
  };
}
