# The fleet: nixosConfigurations, composed from the lock. compose reads the
# committed lock and produces a configuration per buildable host; packagesFor
# builds palm's own native packages (irohd, the relay) for a host's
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
      # palm overrides the `data` input with a content-addressed store path
      # holding the freshly-written lock; the feature tree comes from its pin.
      lock = builtins.fromJSON (builtins.readFile (inputs.data + "/lock"));
      packagesFor = system: {
        irohd = withSystem system ({ config, ... }: config.packages.irohd);
        iroh-relay = withSystem system ({ config, ... }: config.packages.iroh-relay);
      };
    }).nixosConfigurations;
}
