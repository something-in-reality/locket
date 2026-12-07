# How every locket host boots: UEFI firmware loads systemd-boot from the ESP's fallback path, and
# systemd-boot loads the ESP's default NixOS generation, from the ESP mounted at /boot. The disk
# alone decides what boots, so the firmware's variables stay as the platform set them.
#
# configuration.json holds `boot`, the kernel, the initrd and the kernel's command line the
# system boots, which the host's switch and `deploy` compare to decide whether it reboots.
{ config, lib, ... }:
{
  locket.configuration.boot = builtins.mapAttrs (_: builtins.unsafeDiscardStringContext) {
    kernel = "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
    initrd = "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";
    params = lib.concatStringsSep " " config.boot.kernelParams;
  };

  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;

  # Automatic Boot Assessment: each new entry carries a boot counter, and an entry whose boots
  # never reach boot-complete.target is skipped for the generation before. A failed boot ends in
  # a reboot: the failure of locket.nix's check before boot-complete.target, or the kernel's
  # panic timeout.
  boot.loader.systemd-boot.bootCounting.enable = true;

  # The 1 GiB ESP holds the kernel and initrd of each generation it lists, so the number is
  # bounded; a declaration states another where its generations fit. The current generation is
  # always kept.
  boot.loader.systemd-boot.configurationLimit = lib.mkDefault 4;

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
