# What every host has.
{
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

  boot.loader.systemd-boot.enable = true;

  networking.useNetworkd = true;
  time.timeZone = "UTC";
  system.stateVersion = "27.05";
}
