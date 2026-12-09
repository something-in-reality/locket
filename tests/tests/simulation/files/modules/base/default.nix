{
  nixos = { ... }: {
    system.stateVersion = "26.05";
  };
  darwin = { ... }: {
    system.stateVersion = 6;
  };
}
