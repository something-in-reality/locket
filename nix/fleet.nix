# The fleet: nixosConfigurations, composed from the lock. compose reads the
# committed lock and produces a configuration per buildable host; palmFor hands
# each host palm's own native packages (palmd, the relay) built for its
# architecture, so palm never cross-compiles.
{
  inputs,
  withSystem,
  ...
}:
{
  flake.nixosConfigurations =
    (import ./compose.nix {
      lib = inputs.nixpkgs.lib;
      nixpkgs = inputs.nixpkgs;
      disko = inputs.disko;
      root = inputs.data.outPath;
      palmFor = system: {
        palmd = withSystem system ({ config, ... }: config.packages.palmd);
        iroh-relay = withSystem system ({ config, ... }: config.packages.iroh-relay);
      };
    }).nixosConfigurations;
}
