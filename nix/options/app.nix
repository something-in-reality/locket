# An app of the locket, `apps.<app>`: the flake input of its name, placed on hosts.
{ lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) name hostname names;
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

    connect = mkOption {
      type = types.attrsOf (types.either names (types.attrsOf names));
      default = { };
      example = {
        "database/write" = [ "site.notes.v1" ];
        "http/client" = [ "api.example.org" ];
      };
      description = ''
        What the app may call: for each interface, by its package and name, the names it may be
        called with. A name ending in `*` is every name with that prefix, and `*` is every call: the
        only way to list an interface whose calls take no name. The interface is answered by the
        component that exports it; to name another, give an attribute set of the component's name.
      '';
    };
  };
}
