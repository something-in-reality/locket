# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations (compose.nix), with packagesFor supplying palm's native
# binaries at each host's architecture. Beside it, the boot images:
# `enrollImage` and `enrollKexec` (substrate/enroll.nix), the generic
# installer's two deliveries — ISO and kexec bundle; `memberImage`
# (substrate/member.nix), its cloud sibling a droplet enrolls from; and
# `relayImage` (substrate/relay.nix), the mesh's pre-mesh rendezvous. This
# module only wires them; the images live in substrate/.
{
  inputs,
  withSystem,
  ...
}:
let
  enroll = import ./substrate/enroll.nix { inherit inputs withSystem; };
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

    enrollImage = enroll.image;
    enrollKexec = enroll.kexec;
    memberImage = import ./substrate/member.nix { inherit inputs withSystem; };
    relayImage = import ./substrate/relay.nix { inherit inputs withSystem; };
  };
}
