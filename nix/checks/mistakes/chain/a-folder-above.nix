# A folder whose path is not plain.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ ../modules/state/above.nix ];
    users = [ "user" ];
  };
}
