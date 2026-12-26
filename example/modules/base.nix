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

  networking.useNetworkd = true;
  time.timeZone = "UTC";
  system.stateVersion = "27.05";
}
