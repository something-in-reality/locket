# What every host has.
{
  # The file systems and the hardware of `laptop`, by `nixos-generate-config`.
  imports = [ ./hardware.nix ];

  # Locket starts systems with systemd-boot. `nixos-rebuild switch --install-bootloader` makes it the boot loader of
  # this machine in place of any other.
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;

  networking.networkmanager.enable = true;
  system.stateVersion = "27.05";
}
