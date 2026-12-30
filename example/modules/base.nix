# What every host has.
{ inputs, ... }:
{
  # The disk of the image: `services.locket.state` survives a restart, and nothing else.
  imports = [ inputs.locket.nixosModules.disk ];

  boot.loader.systemd-boot.enable = true;

  networking.useNetworkd = true;
  time.timeZone = "UTC";
  system.stateVersion = "27.05";
}
