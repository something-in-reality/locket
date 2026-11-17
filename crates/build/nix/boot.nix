# How every belmont host boots: UEFI firmware loads systemd-boot from the ESP's fallback path, and
# systemd-boot loads the ESP's default NixOS generation, from the ESP mounted at /boot. The disk
# alone decides what boots, so the firmware's variables stay as the platform set them.
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;

  # Automatic Boot Assessment: each new entry carries a boot counter, and an entry whose boots
  # never reach boot-complete.target is skipped for the generation before.
  boot.loader.systemd-boot.bootCounting.enable = true;

  # The 1 GiB ESP holds the newest four generations, and nix's garbage collector runs daily over
  # generations older than a week, so the ESP and /nix stay bounded. The current generation is
  # always kept.
  boot.loader.systemd-boot.configurationLimit = 4;
  nix.gc = {
    automatic = true;
    dates = "daily";
    options = "--delete-older-than 7d";
  };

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
