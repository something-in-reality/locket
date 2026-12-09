# The part every host of the fixture locket is: each class's state version, and the sealed file
# `token`, which each user reads and finds at `.config/token`; and on a Mac the launchd daemon
# `sync`, which reads the sealed file `sync-key`. Its home holds `.config/base`.
{
  nixos =
    { lib, ... }:
    {
      system.stateVersion = lib.trivial.release;
      locket.secrets.users.token.path = ".config/token";
    };
  darwin = {
    system.stateVersion = 6;
    locket.secrets.users.token.path = ".config/token";
    locket.secrets.services.sync.sync-key = true;
    launchd.daemons.sync.command = "/usr/bin/true";
  };
}
