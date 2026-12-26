# What a machine of a test has beside its system: the shell of the test's driver, and virtual hardware.
{ lib, modulesPath, ... }:
{
  imports = [
    "${modulesPath}/testing/test-instrumentation.nix"
    "${modulesPath}/profiles/minimal.nix"
  ];
  fileSystems = {
    "/" = {
      device = "/dev/disk/by-partlabel/root";
      fsType = "ext4";
    };
    "/boot" = {
      device = "/dev/disk/by-partlabel/esp";
      fsType = "vfat";
    };
  };
  # By this directory the driver copies files.
  fileSystems."/tmp/shared" = {
    device = "shared";
    fsType = "virtiofs";
  };
  boot = {
    initrd.availableKernelModules = [
      "virtio_pci"
      "virtio_blk"
      "virtio_console"
    ];
    loader.systemd-boot.enable = true;
    loader.timeout = 0;
    loader.efi.canTouchEfiVariables = false;
  };
  networking = {
    useDHCP = false;
    useNetworkd = true;
    firewall.enable = false;
  };
  services.resolved.enable = false;
  systemd.network.wait-online.enable = false;
  system.stateVersion = lib.mkDefault "27.05";
}
