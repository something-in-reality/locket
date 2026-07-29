# The pool: the lock's layout mounted, a tmpfs root so a reboot is a
# reinstall, /nix and /persist bound out of the pool, and the derived
# persist set — belmont.persist, contributed by the module that owns each
# path, never declared by a host. Everything else starts empty.
{ impermanence, layout }:
{ config, lib, ... }:
let
  # The layout comes from the lock — the one copy image assembly also reads,
  # so the disk that was written and the disk being mounted cannot drift.
  byLabel =
    label:
    lib.findFirst (p: p.Label == label) (throw "the lock's layout carries no `${label}` partition") (
      lib.attrValues layout.partitions
    );
  device = label: "/dev/disk/by-partlabel/${(byLabel label).Label}";

  # What survives on any member, then what this system's modules declare.
  directories = [
    { directory = "/var/lib/nixos"; }
    { directory = "/var/lib/systemd"; }
    { directory = "/var/log"; }
  ]
  ++ map (p: {
    inherit (p)
      directory
      user
      group
      mode
      ;
  }) config.belmont.persist;
in
{
  imports = [ impermanence.nixosModules.impermanence ];

  fileSystems."/" = {
    device = "tmpfs";
    fsType = "tmpfs";
    options = [
      "defaults"
      "size=50%"
      "mode=0755"
    ];
  };

  fileSystems."/boot" = {
    device = device "esp";
    fsType = (byLabel "esp").Format;
    options = [ "umask=0077" ];
  };

  # The binds' source: stage 1 must mount the pool before anything bound
  # from it. autoResize because repart grows the partition and not the
  # filesystem in it.
  fileSystems."/pool" = {
    device = device "pool";
    fsType = (byLabel "pool").Format;
    neededForBoot = true;
    autoResize = true;
  };

  fileSystems."/nix" = {
    device = "/pool/nix";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };
  fileSystems."/persist" = {
    device = "/pool/persist";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  environment.persistence."/persist" = {
    hideMounts = true;
    inherit directories;
    files = [
      "/etc/machine-id"
      "/etc/ssh/ssh_host_ed25519_key"
      "/etc/ssh/ssh_host_ed25519_key.pub"
      "/etc/ssh/ssh_host_rsa_key"
      "/etc/ssh/ssh_host_rsa_key.pub"
    ];
  };
}
