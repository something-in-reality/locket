# Every belmont host's filesystems. The root is tmpfs, so each boot starts it empty. The disk holds
# two partitions, found by label: the ESP, mounted at /boot, and the pool, mounted at /pool, which
# holds what persists. /nix, /var and /etc/machine-id bind from the same paths under /pool.
#
# The disk is image.nix's image, written to a disk of any size. On each boot the initrd's
# systemd-repart grows the pool into the space after it, and the pool's filesystem grows to its
# partition once mounted.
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
    options = [
      "fmask=0077"
      "dmask=0077"
    ];
  };

  # Mounted after repart, which resizes the partition beneath it.
  fileSystems."/pool" = {
    device = "/dev/disk/by-partlabel/pool";
    fsType = "ext4";
    neededForBoot = true;
    autoResize = true;
    options = [ "x-systemd.after=systemd-repart.service" ];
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

  # In place before systemd starts, which reads the machine id first and writes it on first boot.
  fileSystems."/etc/machine-id" = {
    device = "/pool/etc/machine-id";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  # repart resolves the ESP's partition to the disk holding it.
  boot.initrd.systemd.repart = {
    enable = true;
    device = "/dev/disk/by-partlabel/esp";
  };

  # The pool, as the image creates it and each boot grows it: last on the disk, so it grows into the
  # space after it.
  systemd.repart.partitions."20-pool" = {
    Type = "linux-generic";
    Label = "pool";
    Format = "ext4";
  };
}
