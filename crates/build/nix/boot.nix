# The boot contract, one for every belmont host. One image format means one
# story: every host boots UEFI through systemd-boot, runs the systemd initrd,
# and logs to a serial console from the kernel's first line. The initrd
# imports the ESP credential systemd-stub packs for the daemon
# (bin/host/nixos/nix/default.nix spells the chain), and it is where repart
# instantiates the layout on first boot (pool.nix).
#
# The consoles and the initrd's storage drivers are the union of what metal
# and a cloud guest need, because the UKI that carries these kernel parameters
# is the generic system's and is byte-identical for every host of a system
# system. The serial port is named last, so it owns /dev/console on both: a
# headless bench and a cloud instance are read the same way.
{ pkgs, ... }:
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  boot.initrd.systemd.enable = true;

  boot.kernelParams = [
    "console=tty0"
    (if pkgs.stdenv.hostPlatform.isAarch64 then "console=ttyAMA0,115200" else "console=ttyS0,115200")
  ];

  # boot.initrd.includeDefaultModules already carries SATA, NVMe, SCSI and
  # USB HID; these are the storage drivers outside it: virtio block and its
  # bus for a guest, virtio_scsi for a cloud platform's persistent disk, and
  # USB mass storage for a machine booted from a stick. No guest agent and no
  # metadata reading: the credential is inside the image, and the machine
  # learns nothing about itself from a provider.
  boot.initrd.availableKernelModules = [
    "virtio_blk"
    "virtio_pci"
    "virtio_scsi"
    "uas"
    "usb_storage"
  ];
}
