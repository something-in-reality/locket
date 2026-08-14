# The host daemon's build: the crate's binary, contributed to every host's
# pkgs under the name the module beside this file launches it by.
{ ... }:
{
  perSystem =
    { config, ... }:
    {
      packages.belmont-nixos = config.workspace.bin "belmont-nixos" "-p belmont-nixos";
      workspace.hostPackages = { inherit (config.packages) belmont-nixos; };
    };
}
