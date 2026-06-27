# The interpreter, exposed as a flake function: `lib.composeLock` takes a lock
# (facts + a content-pin to the feature tree) and returns nixosConfigurations,
# one per buildable host. palm's flake is thus coupled to no cluster repo — the
# CLI applies composeLock to the lock it has just written. packagesFor builds
# palm's own native packages (irohd, the relay) for a host's architecture, so
# palm never cross-compiles.
{
  inputs,
  withSystem,
  ...
}:
{
  flake.lib.composeLock =
    lock:
    (import ./compose.nix {
      lib = inputs.nixpkgs.lib;
      nixpkgs = inputs.nixpkgs;
      disko = inputs.disko;
      inherit lock;
      packagesFor = system: {
        irohd = withSystem system ({ config, ... }: config.packages.irohd);
        iroh-relay = withSystem system ({ config, ... }: config.packages.iroh-relay);
      };
    }).nixosConfigurations;
}
