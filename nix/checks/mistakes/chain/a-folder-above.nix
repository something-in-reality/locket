# A folder whose path is not plain.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ "state/above" ];
    users = [ "user" ];
  };
}
