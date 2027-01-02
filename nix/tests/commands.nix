# Nix as `host.nix` gives it to `locket`, for a machine with a service of its own.
{ config, ... }:
{
  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
  ];
  systemd.services.locket.path = [ config.nix.package ];
}
