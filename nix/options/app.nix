# An app of the locket, `apps.<app>`: the flake input of its name. Its world says what it may call.
{ lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) name hostname;
in
{
  options = {
    hosts = mkOption {
      type = types.listOf name;
      example = [ "cloud" ];
      description = "The host the app runs on: one.";
    };

    hostnames = mkOption {
      type = types.listOf hostname;
      default = [ ];
      example = [ "example.org" ];
      description = "The hostnames the app serves.";
    };
  };
}
