# The pool: the layout's two partitions mounted, a tmpfs root so a reboot is a
# reinstall, /nix and /persist bound out of the pool, and the persist set — the
# readable list of what survives that reboot. Everything else is reborn at boot.
{ impermanence }:
{ config, lib, ... }:
let
  layout = import ./layout.nix;
  by = part: "/dev/disk/by-partlabel/${part.Label}";

  # The host's persist facts from the lock: declared directories plus every
  # delivered secret's destination, ownership derived by palm.
  facts = config.cluster.hosts.${config.networking.hostName}.persist or [ ];
  of = kind: lib.filter (p: p.kind == kind) facts;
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
    device = by layout.esp;
    fsType = layout.esp.Format;
    options = [ "umask=0077" ];
  };

  # The binds' source: stage 1 must mount the pool before anything bound from
  # it. autoResize because repart grows the partition and not the filesystem
  # in it.
  fileSystems."/pool" = {
    device = by layout.pool;
    fsType = layout.pool.Format;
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
    directories = [
      "/var/lib/nixos"
      # The identity key's home — every member holds one.
      "/var/lib/012-member"
      "/var/lib/systemd"
      "/var/log"
    ]
    ++ map (p: {
      directory = p.path;
      inherit (p) user group mode;
    }) (of "dir");
    files = [
      "/etc/machine-id"
      "/etc/ssh/ssh_host_ed25519_key"
      "/etc/ssh/ssh_host_ed25519_key.pub"
      "/etc/ssh/ssh_host_rsa_key"
      "/etc/ssh/ssh_host_rsa_key.pub"
    ]
    ++ map (p: {
      file = p.path;
      parentDirectory = { inherit (p) user group; };
    }) (of "file");
  };
}
