# What every host has.
{
  # Locket starts systems with systemd-boot. `nixos-rebuild switch --install-bootloader` makes it the boot loader of
  # a machine in place of any other.
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;

  networking.networkmanager.enable = true;
}
