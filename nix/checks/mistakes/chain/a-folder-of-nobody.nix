# A folder of a user whom the host does not have.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ "state/user" ];
    users = [ "user" ];
  };
}
