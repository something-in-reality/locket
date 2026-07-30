# belmont's lib: the contract the outside consumes. `composeLock` is the
# one interpreter — { lock, topology } → nixosConfigurations (compose.nix),
# with packagesFor supplying the plane's binaries at each host's
# architecture: the union of what the crates contribute through
# `workspace.member`, each beside the module that launches it. This module
# only wires it.
{
  inputs,
  withSystem,
  ...
}:
let
  packagesFor = system: withSystem system ({ config, ... }: config.workspace.member);
in
{
  flake.lib = {
    composeLock =
      {
        lock,
        topology ? null,
        trusted ? [ ],
      }:
      (import ./compose.nix {
        lib = inputs.nixpkgs.lib;
        inherit (inputs) impermanence;
        inherit
          lock
          topology
          trusted
          packagesFor
          ;
        belmont = "${inputs.self}";
      }).nixosConfigurations;
  };
}
