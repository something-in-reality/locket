# `lib.composeLock`: takes a lock and returns nixosConfigurations. packagesFor
# supplies palm's native binaries at the host's architecture — no cross-compile.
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
      inherit lock;
      packagesFor = system: {
        palm = withSystem system ({ config, ... }: config.packages.palm);
        irohd = withSystem system ({ config, ... }: config.packages.irohd);
        palmd = withSystem system ({ config, ... }: config.packages.palmd);
        iroh-relay = withSystem system ({ config, ... }: config.packages.iroh-relay);
        iggy-server = withSystem system ({ config, ... }: config.packages.iggy-server);
      };
    }).nixosConfigurations;
}
