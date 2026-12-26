# What every host has.
{
  # The file systems and the hardware of `laptop`, by `nixos-generate-config`.
  imports = [ ./hardware.nix ];

  # Locket starts systems with systemd-boot. It replaces any other boot loader of this machine.
  boot.loader.systemd-boot.enable = true;

  networking.networkmanager.enable = true;
  system.stateVersion = "27.05";
}
