# A disk whose partition `persist` is the root, as with Locket 0.7.
{
  fileSystems = {
    "/" = {
      device = "/dev/disk/by-partlabel/persist";
      fsType = "ext4";
    };
    "/boot" = {
      device = "/dev/disk/by-partlabel/esp";
      fsType = "vfat";
    };
  };
  systemd.tmpfiles.rules = [ "d /home/alice/notes 0700 alice users" ];
}
