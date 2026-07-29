# belmont's lib: the contracts the outside consumes. `composeLock` is the
# one interpreter — { lock, topology } → nixosConfigurations (compose.nix),
# with packagesFor supplying the plane's binaries at each host's
# architecture. `buildApp` compiles an app repo's component. This module
# only wires them.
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
          iggy-server
          belmont-nixos
          belmont-log-credential
          ;
      }
    );
in
{
  flake.lib = {
    # buildApp: an app repo re-exports this to compile its component (nix/build/app.nix).
    buildApp = import ./build/app.nix { inherit withSystem; };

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
