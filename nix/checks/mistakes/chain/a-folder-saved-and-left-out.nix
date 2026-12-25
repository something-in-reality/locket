# A folder for the backup in one that it leaves out.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ ../modules/state/twice.nix ];
    users = [ "user" ];
  };
}
