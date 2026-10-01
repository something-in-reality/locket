# The host daemon's package, which every host's package set carries under the name the module
# beside this file launches it by.
{ ... }:
{
  hostPackages.belmont-nixos = workspace: workspace.bin "belmont-nixos" "-p belmont-nixos";
}
