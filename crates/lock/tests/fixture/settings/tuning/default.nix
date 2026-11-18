{
  nixos.nix.settings.auto-optimise-store = true;
  darwin = {
    nix.optimise.automatic = true;
    system.stateVersion = 6;
  };
}
