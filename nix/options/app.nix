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
      description = "The hosts the app runs on: one, if its world imports `wasi:filesystem`, whose folder of state is there alone. A request goes to the proxy's own, or else to the first that answers.";
    };

    hostnames = mkOption {
      type = types.listOf hostname;
      default = [ ];
      example = [ "example.org" ];
      description = "The hostnames the app serves.";
    };
  };
}
