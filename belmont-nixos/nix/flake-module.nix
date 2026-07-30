# The member daemon's build: both bins of the crate — the daemon and the
# secrets opener are one boot path, the same credential, the same derivation
# family — contributed to every member host's pkgs under the name the
# module beside this file launches them by.
{ ... }:
{
  perSystem =
    { config, ... }:
    {
      packages.belmont-nixos = config.workspace.bin "belmont-nixos" "-p belmont-nixos";
      workspace.member = { inherit (config.packages) belmont-nixos; };
    };
}
