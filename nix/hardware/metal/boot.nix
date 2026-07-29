# The metal boot contract: systemd-boot on EFI, the console the kernel speaks
# on, and the initrd modules nixpkgs' default set omits — no per-host hardware
# config exists anywhere.
{ pkgs, ... }:
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  # The systemd initrd: it imports the ESP credential systemd-stub packs for
  # the daemon (belmont-nixos/nix spells the chain), and it is where repart
  # instantiates the layout on first boot (pool.nix).
  boot.initrd.systemd.enable = true;
  # First boot is never invisible: the kernel speaks on the display and the
  # platform serial port both; serial last, so a headless bench owns
  # /dev/console.
  boot.kernelParams = [
    "console=tty0"
    (if pkgs.stdenv.hostPlatform.isAarch64 then "console=ttyAMA0,115200" else "console=ttyS0,115200")
  ];
  # boot.initrd.includeDefaultModules already carries SATA, NVMe, SCSI and USB
  # HID; USB mass storage and virtio are outside it.
  boot.initrd.availableKernelModules = [
    "uas"
    "usb_storage"
    "virtio_blk"
    "virtio_pci"
  ];
}
