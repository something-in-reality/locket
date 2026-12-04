# lib.locket: what the locket requires beside its hosts, from `configuration`, which `build`
# writes as TOML, the declaration tree `infrastructure` and the locket's locked flake `inputs`:
# the `locket` module of each part of the configuration's `modules`, the parts of
# `[locket] modules`, evaluated by nixpkgs' `lib.evalModules`. Its `config.locket.requirements` is
# provider::Requirements, which `build` reads as the locket's own.
{
  configuration,
  infrastructure,
  inputs,
}:
let
  inherit (inputs.nixpkgs) lib;
  parts = import ./parts.nix { inherit lib infrastructure; };
in
lib.evalModules {
  specialArgs = { inherit inputs; };
  modules = [ ./modules/requires.nix ] ++ map (parts.module "locket") configuration.modules;
}
