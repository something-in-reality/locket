# The seed image: a generic NixOS a fresh cloud host boots from. The provider
# births the box from this image; it comes up as NixOS and is converged as an
# ordinary host afterward. Bootstrapping is image-only — there is no SSH path —
# so this one file is the whole of how a bare machine joins.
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
