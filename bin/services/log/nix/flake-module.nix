# belmont-log's flake outputs: the package every host's package set carries, and the NixOS module
# compose imports into every system.
{ ... }:
{
  hostPackages.belmont-log = { bin, ... }: bin "belmont-log" "-p belmont-log";

  flake.nixosModules.belmont-log = ./module.nix;
}
