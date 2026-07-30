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
  # What repart would create on an empty disk, created here instead: a pool
  # shipped whole is one repart only grows, so its directories ride along.
  # A pool with none of them carries no store and no persist root, so both
  # binds this system boots through fail (nix/hardware/pool.nix) — the lock
  # naming none is refused here, where a person is still reading, rather than
  # at the first boot of a disk that cannot mount.
  directories =
    let
      declared = pool.MakeDirectories or "";
    in
    if declared == "" then
      throw "the lock's `pool` partition declares no MakeDirectories — a pool with no directories to make carries neither the store nor the persist root this system binds"
    else
      lib.splitString " " declared;
  # The load-db manifest for the shipped closure, placed under the contract's
  # own name — the name the daemon reads it back by. It is placed writable
  # because make-ext4-fs writes the same manifest under a name of its own and
  # lands identical bytes over this one wherever the two names agree; where a
  # nixpkgs release renames it, the pool still carries the contract's.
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
