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

  # What survives on any member, then what this host's lock adds.
  directories = [
    { directory = "/var/lib/nixos"; }
    # The identity key's home — every member holds one.
    { directory = "/var/lib/012-member"; }
    # Where every delivered credential lands — every member is pushed at
    # least its own opener. The files are 0600, so the directory is root's.
    {
      directory = "/var/lib/secrets";
      mode = "0700";
    }
    { directory = "/var/lib/systemd"; }
    { directory = "/var/log"; }
  ]
  ++ map (p: {
    directory = p.path;
    inherit (p) user group mode;
  }) (of "dir");

  # A file inside a persisted directory rides that mount; a second mount over
  # the same path would race the first.
  covered = p: lib.any (d: lib.hasPrefix "${d.directory}/" p.path) directories;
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
    inherit directories;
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
    }) (lib.filter (p: !covered p) (of "file"));
  };
}
