# Every belmont host's filesystems. The root is tmpfs, so each boot starts it empty. The disk holds
# two partitions, found by label: the ESP, mounted at /boot, and the pool, mounted at /pool, which
# holds what persists. /nix, /var, /home and /etc/machine-id bind from the same paths under /pool.
#
# The disk is image.nix's image, written to a disk of any size. At boot the initrd's systemd-repart
# grows the pool's partition into the space after it, and the pool's filesystem then grows to fill
# the partition.
{
  fileSystems."/" = {
    device = "none";
    fsType = "tmpfs";
    options = [ "mode=0755" ];
  };

  # Readable by root alone: the ESP holds the host's credential.
  fileSystems."/boot" = {
    device = "/dev/disk/by-partlabel/esp";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };

  fileSystems."/pool" = {
    device = "/dev/disk/by-partlabel/pool";
    fsType = "ext4";
    # Reads write no access times.
    options = [ "noatime" ];
    neededForBoot = true;
    autoResize = true;
  };

  fileSystems."/nix" = {
    device = "/pool/nix";
    fsType = "none";
    options = [ "bind" ];
  };

  fileSystems."/var" = {
    device = "/pool/var";
    fsType = "none";
    options = [ "bind" ];
  };

  # In place before activation, which creates each user's home.
  fileSystems."/home" = {
    device = "/pool/home";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  # In place before systemd starts, which reads the machine id first and writes it on first boot.
  fileSystems."/etc/machine-id" = {
    device = "/pool/etc/machine-id";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  # systemd writes the machine id straight into the bound pool file. systemd-machine-id-commit
  # commits a tmpfs-backed id, and the bind's mount point would start it on every boot.
  systemd.suppressedSystemUnits = [ "systemd-machine-id-commit.service" ];

  # repart resolves the ESP's partition to the disk holding it.
  boot.initrd.systemd.repart = {
    enable = true;
    device = "/dev/disk/by-partlabel/esp";
  };

  # repart grows the pool's partition beneath the mounted pool, as it grows a mounted root. The
  # mount keeps the disk busy, so udev's reread of the table repart writes sends change events, and
  # the pool's device stays plugged beneath its mount.
  boot.initrd.systemd.services.systemd-repart.after = [ "sysroot-pool.mount" ];

  # The pool, as the image creates it and each boot grows it: last on the disk, so it grows into the
  # space after it.
  systemd.repart.partitions."20-pool" = {
    Type = "linux-generic";
    Label = "pool";
    Format = "ext4";
  };
}
