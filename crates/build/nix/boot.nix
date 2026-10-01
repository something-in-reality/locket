# How every belmont host boots: UEFI firmware loads systemd-boot from the ESP's fallback path, and
# systemd-boot loads the ESP's default NixOS generation, from the ESP mounted at /boot. The disk
# alone decides what boots, so the firmware's variables stay as the platform set them.
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;

  # The initrd runs systemd, whose systemd-repart grows the pool (filesystem.nix).
  boot.initrd.systemd.enable = true;

  # The consoles the targets present: GCE's serial port, and Apple Virtualization's virtio console.
  # The last console present is /dev/console.
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=hvc0"
  ];

  # The drivers of the targets' disks and console: virtio for Apple Virtualization, and virtio SCSI
  # for GCE.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
    "virtio_scsi"
  ];
}
