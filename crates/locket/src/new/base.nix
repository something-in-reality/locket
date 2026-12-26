# What every host has.
{
  # The file systems and the hardware of `laptop`, by `nixos-generate-config`.
  imports = [ ./hardware.nix ];

  networking.networkmanager.enable = true;
  system.stateVersion = "27.05";
}
