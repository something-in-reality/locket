# The metal boot contract: systemd-boot on EFI, a broad initrd module set so
# hardware binds at boot — no per-host hardware config exists anywhere.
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
}
