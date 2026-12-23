# A folder that is left out of the backup of none that is kept.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ "state/glob" ];
    users = [ "user" ];
  };
}
