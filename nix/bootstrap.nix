# Cloud bootstrap — fenced and temporary. A generic seed image births a fresh
# cloud host as NixOS (kexec'd guests fall off DO's fabric — the day that
# proved it is in the ledger); the box converges as a buildable host
# afterward. This dies when mesh-native deploy can bring up a bare host
# directly, so it is walled off in one file.
{ inputs, ... }:
{
  perSystem =
    { ... }:
    {
      packages.digitalocean-image =
        (inputs.nixpkgs.lib.nixosSystem {
          system = "x86_64-linux";
          modules = [
            "${inputs.nixpkgs}/nixos/modules/virtualisation/digital-ocean-image.nix"
            (import (inputs.data + "/features/identity-ssh/default.nix")).nixos
            (
              { pkgs, ... }:
              {
                # deploy observes a newborn's hardware before its first converge.
                environment.systemPackages = [ pkgs.nixos-facter ];
                system.stateVersion = "25.11";
              }
            )
          ];
        }).config.system.build.digitalOceanImage;
    };
}
