# A NixOS host's disk and boot. The root is tmpfs, so each boot starts it empty. The disk holds two
# partitions, found by label: the ESP, mounted at /boot, which holds the host's credential, and
# `persist`, mounted at /persist, which holds what persists and which this module states as
# `locket.persistence.root`. /nix and /etc/machine-id bind from the same paths under /persist,
# impermanence binds each path persistence.nix keeps, and /tmp is /persist's, emptied at each boot.
#
# The disk is image.nix's image, written to a disk of any size: at boot the initrd's systemd-repart
# grows the partition `persist` into the space after it, and its filesystem grows to fill it.
# UEFI firmware loads systemd-boot from the ESP's fallback path, so the disk alone decides what
# boots.
{ self }:
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  # The mount point of what persists, which holds each kept path at the same path below it.
  persist = "/persist";
in
{
  imports = [ self.inputs.impermanence.nixosModules.default ];

  locket.persistence.root = persist;

  fileSystems."/" = {
    device = "none";
    fsType = "tmpfs";
    options = [ "mode=0755" ];
  };

  # Readable by root alone.
  fileSystems."/boot" = {
    device = "/dev/disk/by-partlabel/esp";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };

  fileSystems.${persist} = {
    device = "/dev/disk/by-partlabel/persist";
    fsType = "ext4";
    options = [ "noatime" ];
    neededForBoot = true;
    autoResize = true;
  };

  fileSystems."/nix" = {
    device = "${persist}/nix";
    fsType = "none";
    options = [ "bind" ];
  };

  # /tmp is on /persist and emptied at each boot: what a program writes there, as nix writes each
  # NAR it publishes, is not held in memory.
  environment.persistence.${persist}.directories = [
    {
      directory = "/tmp";
      mode = "1777";
    }
  ];
  boot.tmp.cleanOnBoot = true;

  # In place before systemd starts, which reads the machine id first and writes it on first boot.
  fileSystems."/etc/machine-id" = {
    device = "${persist}/etc/machine-id";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  # systemd writes the machine id straight into the bound file; systemd-machine-id-commit
  # would start on every boot for the bind's mount point.
  systemd.suppressedSystemUnits = [ "systemd-machine-id-commit.service" ];

  # repart resolves the ESP's partition to the disk holding it, and grows the partition `persist`
  # beneath its mounted filesystem, as it grows a mounted root.
  boot.initrd.systemd.repart = {
    enable = true;
    device = "/dev/disk/by-partlabel/esp";
  };
  boot.initrd.systemd.services.systemd-repart.after = [
    "${utils.escapeSystemdPath "/sysroot${persist}"}.mount"
  ];

  # The partition `persist`, last on the disk, so it grows into the space after it.
  systemd.repart.partitions."20-persist" = {
    Type = "linux-generic";
    Label = "persist";
    Format = "ext4";
  };

  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;
  # Automatic Boot Assessment: each entry a switch installs is counted for one boot, blessed once
  # the boot reaches boot-complete.target (nixos.nix), and passed over for the entry before where
  # it does not.
  boot.loader.systemd-boot.bootCounting = {
    enable = true;
    tries = 1;
  };
  # The 1 GiB ESP holds the kernel and initrd of each generation it lists.
  boot.loader.systemd-boot.configurationLimit = lib.mkDefault 4;

  # The kernel's consoles, the last present being /dev/console: the first serial port, the virtio
  # console, and on aarch64 the PL011 serial port; the reboot 10 s after a panic; and a panic when
  # the initrd reaches emergency.target, so a boot that fails in the initrd ends in a reboot.
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=hvc0"
  ]
  ++ lib.optional pkgs.stdenv.hostPlatform.isAarch64 "console=ttyAMA0,115200"
  ++ [
    "panic=10"
    "boot.panic_on_fail"
  ];

  # The initrd's drivers for virtio disks, virtio SCSI disks and the virtio console.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
    "virtio_scsi"
  ];
}
