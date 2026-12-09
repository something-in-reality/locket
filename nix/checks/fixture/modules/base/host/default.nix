# The part every host of the fixture locket is: each class's state version, and on NixOS the
# sealed file `token`, which each user reads and finds at `.config/token`. Its home holds
# `.config/base`.
{
  nixos =
    { lib, ... }:
    {
      system.stateVersion = lib.trivial.release;
      locket.secrets.users.token.path = ".config/token";
    };
  darwin.system.stateVersion = 6;
}
