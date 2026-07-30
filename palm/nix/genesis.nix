# The genesis pool: one host's closure as the finished ext4 filesystem
# `palm build --with-closure` hands to disk assembly, so the machine
# converges before any log exists. What it carries beyond the layout's
# directories is protocol/pool.json's agreement — the closure under
# nix/store, the registration the first switch loads into the nix db, and
# the pointer naming the toplevel — read here at build and by the daemon's
# genesis converge at boot. make-ext4-fs runs mkfs under fakeroot, so the
# store lands root-owned out of the build sandbox.
{ contract, layout }:
{
  config,
  pkgs,
  lib,
  modulesPath,
  ...
}:
let
  pool = lib.findFirst (
    p: p.Label == "pool"
  ) (throw "the lock's layout carries no `pool` partition") (lib.attrValues layout.partitions);
  # The directories repart makes on an empty disk, made here for a pool
  # shipped whole. A lock naming none is refused at build, while a person is
  # still reading.
  directories =
    let
      declared = pool.MakeDirectories or "";
    in
    if declared == "" then
      throw "the lock's `pool` partition declares no MakeDirectories — a pool with no directories to make carries neither the store nor the persist root this system binds"
    else
      lib.splitString " " declared;
  # The load-db manifest for the shipped closure, under the contract's own
  # name — the name the daemon reads it back by. Placed writable:
  # make-ext4-fs lands the identical bytes over it wherever nixpkgs' own
  # name for the manifest agrees with the contract's.
  closure = pkgs.buildPackages.closureInfo { rootPaths = [ config.system.build.toplevel ]; };
in
{
  # The path stays a path value: interpolating it would drag the whole
  # nixpkgs tree through the string's context.
  system.build.pool = pkgs.callPackage (modulesPath + "/../lib/make-ext4-fs.nix") {
    storePaths = [ config.system.build.toplevel ];
    volumeLabel = pool.Label;
    populateImageCommands = ''
      mkdir -p ${lib.concatMapStringsSep " " (d: "./files${d}") directories}
      install -m 0644 ${closure}/registration ./files/${contract.registration}
      ln -s ${config.system.build.toplevel} ./files/${contract.toplevel}
    '';
  };
}
