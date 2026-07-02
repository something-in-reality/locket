# The metal platform: palm's one disk rule and boot contract, the same for
# every bare machine. The install image formats the disk present (GPT: ESP +
# root) and stamps these partlabels; a composed system mounts by them, so no
# device path or per-host hardware appears anywhere in config. initrd carries
# the installer's broad module set — hardware binds at boot, not in the repo.
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  boot.initrd.availableKernelModules = [
    "ahci"
    "nvme"
    "sd_mod"
    "sr_mod"
    "uas"
    "usb_storage"
    "usbhid"
    "virtio_blk"
    "virtio_pci"
    "xhci_pci"
  ];
  fileSystems."/" = {
    device = "/dev/disk/by-partlabel/disk-main-root";
    fsType = "ext4";
  };
  fileSystems."/boot" = {
    device = "/dev/disk/by-partlabel/disk-main-ESP";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };
}
