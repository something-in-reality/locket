# How every belmont host boots: UEFI firmware loads systemd-boot from the ESP's fallback path, and
# systemd-boot loads the ESP's default NixOS generation, from the ESP mounted at /boot. The disk
# alone decides what boots, so the firmware's variables stay as the platform set them.
{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;

  # Automatic Boot Assessment: each new entry carries a boot counter, and an entry whose boots
  # never reach boot-complete.target is skipped for the generation before. A failed boot ends in
  # a reboot: the failure of belmont.nix's check before boot-complete.target, or the kernel's
  # panic timeout.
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

  # The kernel's consoles: the first serial port and the virtio console, the last one present being
  # /dev/console; the reboot 10 s after a panic; and a panic when the initrd reaches
  # emergency.target, which NixOS's initrd raises for this parameter, so a boot that fails in the
  # initrd ends in a reboot too.
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=hvc0"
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
