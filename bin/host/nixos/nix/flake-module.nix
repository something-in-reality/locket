# belmont-nixos's flake outputs: the package every host's package set carries, and the NixOS module
# compose imports into every system.
{ ... }:
{
  hostPackages.belmont-nixos = { bin, ... }: bin "belmont-nixos" "-p belmont-nixos";

  flake.nixosModules.belmont = ./module.nix;
}
