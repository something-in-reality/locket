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
  directories = lib.splitString " " (pool.MakeDirectories or "");
in
# The registration's name is make-ext4-fs's own; the contract records it
# rather than renaming it. This assert is where a change to either side of
# that agreement surfaces.
assert contract.registration == "nix-path-registration";
{
  # The path stays a path value: interpolating it would drag the whole
  # nixpkgs tree through the string's context.
  system.build.pool = pkgs.callPackage (modulesPath + "/../lib/make-ext4-fs.nix") {
    storePaths = [ config.system.build.toplevel ];
    volumeLabel = pool.Label;
    populateImageCommands = ''
      mkdir -p ${lib.concatMapStringsSep " " (d: "./files${d}") directories}
      ln -s ${config.system.build.toplevel} ./files/${contract.toplevel}
    '';
  };
}
