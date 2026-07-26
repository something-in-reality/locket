# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations (compose.nix), with packagesFor supplying palm's native
# binaries at each host's architecture. Beside it, the birth artifact: `image`
# (substrate/enroll.nix), the disk a machine is born from. `relayImage`
# (substrate/relay.nix) is the mesh's pre-mesh rendezvous. This module only
# wires them; the artifacts live in substrate/.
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
          iroh-relay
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
        inherit (inputs) disko impermanence;
        inherit lock packagesFor;
      }).nixosConfigurations;

    image = import ./substrate/enroll.nix { inherit inputs withSystem; };
    relayImage = import ./substrate/relay.nix { inherit inputs withSystem; };
  };
}
