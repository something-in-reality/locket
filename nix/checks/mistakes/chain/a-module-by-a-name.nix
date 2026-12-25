# A module by its name, not its path.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ "one" ];
  };
}
