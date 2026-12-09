{
  nixos = { ... }: {
    users.users.dyl.isNormalUser = true;
  };
  darwin = { ... }: {
    users.users.dyl.home = "/Users/dyl";
  };
}
