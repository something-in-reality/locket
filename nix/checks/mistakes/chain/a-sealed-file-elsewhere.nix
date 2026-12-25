# A module with a sealed file, from outside the locket's directory.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ "${../modules/sealed}" ];
    users = [ "user" ];
  };
}
