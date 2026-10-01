# How every belmont host boots: UEFI firmware loads systemd-boot from the ESP's fallback path, and
# systemd-boot the newest of the system's NixOS generations from the ESP at /boot. Each switch
# installs its generation there. The firmware's boot entries stay untouched, so the disk alone
# decides what boots.
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;

  # The initrd runs systemd, which grows the pool before mounting it (filesystem.nix).
  boot.initrd.systemd.enable = true;

  # The consoles the targets present: GCE's serial port, and Apple Virtualization's virtio console.
  # The last console present is /dev/console.
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=hvc0"
  ];

  # The drivers of the targets' disks, network and console: virtio for Apple Virtualization, and
  # NVMe and virtio SCSI for GCE.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_net"
    "virtio_console"
    "nvme"
    "virtio_scsi"
  ];
}
