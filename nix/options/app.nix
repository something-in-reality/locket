# An app of the locket, `apps.<app>`: the flake input of its name, on a host. What it calls is its
# own to say: its world the interfaces, and its `component.toml` the names its world cannot.
{ lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) name hostname;
in
{
  options = {
    host = mkOption {
      type = name;
      example = "cloud";
      description = "The host the app runs on.";
    };

    hostnames = mkOption {
      type = types.listOf hostname;
      default = [ ];
      example = [ "example.org" ];
      description = "The hostnames the app serves.";
    };
  };
}
