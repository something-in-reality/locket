# An app of the locket, `apps.<app>`: the flake input of its name, whose `component` is that of the same name on each host
# (`nix/modules/components.nix`).
{ lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib) name hostname;
in
{
  options = {
    hosts = mkOption {
      type = types.nonEmptyListOf name;
      example = [ "cloud" ];
      description = "The hosts the app runs on: one, if its world imports `wasi:filesystem`, whose folder of state is there alone. A request goes to the proxy's own, or else to the first that answers, in the order of their names.";
    };

    hostnames = mkOption {
      type = types.listOf hostname;
      default = [ ];
      example = [ "example.org" ];
      description = "The hostnames the app serves.";
    };

    secrets = mkOption {
      type = types.attrsOf types.path;
      default = { };
      example.api-key = lib.literalExpression "./apps/site/api-key.secret";
      description = "The sealed files that the app opens, each by the name that the app has for it.";
    };
  };
}
