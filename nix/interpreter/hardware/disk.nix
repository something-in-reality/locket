# The one disk recipe: ESP + a single pool partition; root is tmpfs, so a
# reboot is a reinstall and drift has nowhere to live. `device` is the whole
# target disk — derived by the installer at enrollment (the sole unmounted
# disk), a sentinel at compose time where only the by-partlabel mounts matter.
device: {
  disko.devices = {
    nodev."/" = {
      fsType = "tmpfs";
      mountOptions = [
        "defaults"
        "size=50%"
        "mode=0755"
      ];
    };
    disk.main = {
      type = "disk";
      inherit device;
      content = {
        type = "gpt";
        partitions = {
          ESP = {
            size = "1G";
            type = "EF00";
            content = {
              type = "filesystem";
              format = "vfat";
              mountpoint = "/boot";
              mountOptions = [ "umask=0077" ];
            };
          };
          pool = {
            size = "100%";
            content = {
              type = "filesystem";
              format = "ext4";
              mountpoint = "/pool";
            };
          };
        };
      };
    };
  };
}
