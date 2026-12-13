# The part every host of the fixture locket is: each class's state version; and on a Mac the
# launchd daemon `sync`, which reads the sealed file `sync-key` and is restarted each time it is
# written. Its home holds `.config/base`.
{
  nixos =
    { lib, ... }:
    {
      system.stateVersion = lib.trivial.release;
    };
  darwin = {
    system.stateVersion = 6;
    locket.secrets.sync-key.restartUnits = [ "sync" ];
    launchd.daemons.sync.command = "/usr/bin/true";
  };
}
