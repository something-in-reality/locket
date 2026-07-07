# The metal boot contract: systemd-boot on EFI, a broad initrd module set so
# hardware binds at boot — no per-host hardware config exists anywhere.
{ pkgs, ... }:
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  # First boot is never invisible: the kernel speaks on the display and the
  # platform serial port both; serial last, so a headless bench owns
  # /dev/console.
  boot.kernelParams = [
    "console=tty0"
    (if pkgs.stdenv.hostPlatform.isAarch64 then "console=ttyAMA0,115200" else "console=ttyS0,115200")
  ];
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
