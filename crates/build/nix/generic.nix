# The generic system: the composition every host of a system boots into, and
# the whole of what a disk image carries. It is nix, the mesh and the daemon
# (the boot contract, the pool, and belmont-nixos with its options) and no
# host's configuration at all, so one system has one toplevel and one UKI
# naming it. A host reaches its own configuration by converging;
# `modules` is what compose.nix adds to make that host's closure, and the
# generic system adds nothing.
#
# `nixpkgs` is the lock's pin as a fetchTree node, and fetchTree verifies the
# hash against what it fetches. `belmont` is a flake ref to the belmont that
# evaluates this file: the running binary's own provenance, which the builder
# holds to the revision the lock pins.
{
  nixpkgs,
  belmont,
  system,
  modules ? [ ],
}:
let
  src = builtins.getFlake belmont;
  pkgs = (builtins.fetchTree nixpkgs).outPath;
  nixosSystem = import (pkgs + "/nixos/lib/eval-config.nix");

  # What the pool carries, by name: the agreement between the filesystem
  # build lays down and the daemon that converges from it. protocol/pool.json
  # is the one copy; protocol::Pool pins the daemon's constants to it.
  contract = builtins.fromJSON (builtins.readFile (src + "/crates/protocol/pool.json"));

  # The disk the image is partitioned into and the pool module mounts, in
  # repart's own key spellings. protocol/layout.json is the one copy;
  # protocol::Layout renders it, and the assembly that writes the partitions
  # reads the same declaration. It is a constant of the belmont this
  # composition evaluates, read from it rather than handed in, so what nix
  # evaluates is the layout the pinned revision declares.
  layout = builtins.fromJSON (builtins.readFile (src + "/crates/protocol/layout.json"));
in
nixosSystem {
  system = null;
  modules = [
    ./boot.nix
    (import ./pool.nix {
      inherit (src.inputs) impermanence;
      inherit contract layout;
    })
    # The host options (belmont.persist, belmont.topology), defined beside the
    # daemon that consumes them.
    (src + "/bin/host/nixos/nix/options.nix")
    # The daemon: every host runs one, so its module is on them all.
    (src + "/bin/host/nixos/nix")
    {
      nixpkgs.hostPlatform = system;
      nixpkgs.overlays = [ (_: _: src.lib.hostPackagesFor system) ];
    }
  ]
  ++ modules;
}
