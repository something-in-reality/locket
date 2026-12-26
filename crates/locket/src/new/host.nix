# What only `laptop` has.
{
  # Its file systems and its hardware, as `nixos-generate-config --show-hardware-config` prints them.
  imports = [ ./hardware.nix ];

  # The release of NixOS with which the machine was installed. Its data depends on it, so it remains the same.
  system.stateVersion = "27.05";
}
