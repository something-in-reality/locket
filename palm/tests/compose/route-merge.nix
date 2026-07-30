# A fragment defining one option in both classes must yield both
# definitions: the halves are merged by the module system, not by an
# attrset update that would keep the last one alone. Evaluated by
# palm/tests/compose.rs, which asserts both survive.
{
  workspace,
  nixpkgs,
  ...
}:
let
  lib = import (nixpkgs + "/lib");
  route = import (workspace + "/palm/nix/route.nix") { inherit lib; };
  evaluated = lib.evalModules {
    specialArgs.pkgs = { };
    modules = [
      {
        options.environment.systemPackages = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
        };
      }
      (route.classed {
        system.environment.systemPackages = [ "from-system" ];
        nixos =
          { pkgs, ... }:
          {
            environment.systemPackages = [ "from-nixos" ];
          };
      })
    ];
  };
in
evaluated.config.environment.systemPackages
