# The part every host of the fixture locket is: each class's state version; and on a Mac the
# launchd daemon `sync`, which reads the sealed file `sync-key`. Its home holds `.config/base`.
{
  nixos =
    { lib, ... }:
    {
      system.stateVersion = lib.trivial.release;
    };
  darwin =
    { config, ... }:
    {
      system.stateVersion = 6;
      locket.secrets.sync-key = { };
      launchd.daemons.sync = {
        command = "/usr/bin/true";
        serviceConfig.WatchPaths = [ config.locket.secrets.sync-key.path ];
      };
    };
}
