# How every belmont host boots: UEFI through systemd-boot, which keeps the system's generations on
# the ESP at /boot.
{
  boot.loader.systemd-boot.enable = true;
}
