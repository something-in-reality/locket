# The seed image for cloud provisioning: a plain NixOS that boots and is then
# converged as any other host. Bootstrapping is image-only — no SSH path.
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
            {
              system.stateVersion = "25.11";
            }
          ];
        }).config.system.build.digitalOceanImage;
    };
}
