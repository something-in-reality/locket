# lib.compose: a host's system from `configuration`, which `build` writes as TOML; the
# declaration tree `infrastructure`; the locket's locked flake `inputs`; `systems`, the locket's
# systems by host name; and `modules`, lib.modules's of the locket's modules, through nixpkgs'
# `lib.nixosSystem` or nix-darwin's `lib.darwinSystem` by the class of the configuration's
# `system`. Every module takes `inputs`, `systems` and `accounts`, the tree's `accounts/`, as
# arguments: what one host's system takes of another's it reads through `systems`, so the systems
# refer to each other without a cycle while no option one reads depends on the reader, and an
# account's public facts it reads from the account's file.
{ self }:
{
  configuration,
  infrastructure,
  inputs,
  systems,
  modules,
}:
let
  inherit (inputs.nixpkgs) lib;
  class = if lib.hasSuffix "-darwin" configuration.system then "darwin" else "nixos";

  # Each part's store copy, and its module of the host's class, as parts.nix reads them.
  parts = import ./parts.nix { inherit lib infrastructure; };

  # What the core's modules of each class take of the composition: locket's flake and the store
  # copy of each part and file.
  composed = {
    inherit self;
    inherit (parts) source;
  };

  # The configuration as the read-only options under `locket` hold it, with the value of each
  # field `build` leaves out where it is absent: on the base system no name or membership, and on
  # a machine that exists no `machine`.
  defined.locket = {
    name = null;
    membership = null;
    machine = null;
  }
  // configuration;

  specialArgs = {
    inherit inputs systems;
    accounts = "${infrastructure}/accounts";
  };
  imported = [ defined ] ++ modules.${class} ++ map (parts.module class) configuration.modules;
in
{
  nixos = lib.nixosSystem {
    inherit specialArgs;
    modules = [ (import ./modules/nixos composed) ] ++ imported;
  };
  darwin = inputs.nix-darwin.lib.darwinSystem {
    inherit specialArgs;
    modules = [ (import ./modules/darwin composed) ] ++ imported;
  };
}
.${class}
