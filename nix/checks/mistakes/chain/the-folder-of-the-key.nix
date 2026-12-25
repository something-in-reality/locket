# The folder of the locket's key, for the backup.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ ../modules/state/key.nix ];
    users = [ "user" ];
  };
}
