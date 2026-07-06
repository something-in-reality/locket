# The pre-disko layout: ext4 root on disk. Only hosts born before the pool
# recipe declare `layout = "flat"`; the file dies when the last one is reborn.
{
  fileSystems."/" = {
    device = "/dev/disk/by-partlabel/disk-main-root";
    fsType = "ext4";
  };
  fileSystems."/boot" = {
    device = "/dev/disk/by-partlabel/disk-main-ESP";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };
}
