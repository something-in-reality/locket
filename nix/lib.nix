# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations (compose.nix), with packagesFor supplying palm's native
# binaries at each host's architecture. Beside it, `image`
# (substrate/image.nix), the disk a machine boots. This module only wires them;
# the artifacts live in substrate/.
{
  inputs,
  withSystem,
  ...
}:
let
  packagesFor =
    system:
    withSystem system (
      { config, ... }:
      {
        inherit (config.packages)
          palm
          member
          iggy-server
          ;
      }
    );
in
{
  flake.lib = {
    # buildApp: an app repo re-exports this to compile its component (nix/build/app.nix).
    buildApp = import ./build/app.nix { inherit withSystem; };

    composeLock =
      lock:
      (import ./compose.nix {
        lib = inputs.nixpkgs.lib;
        nixpkgs = inputs.nixpkgs;
        inherit (inputs) impermanence;
        inherit lock packagesFor;
      }).nixosConfigurations;

    image = import ./substrate/image.nix { inherit inputs withSystem; };
  };
}
