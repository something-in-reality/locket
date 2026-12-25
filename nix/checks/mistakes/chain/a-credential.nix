# A service that loads a sealed file, on a host without the module that has it.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [ ../modules/service.nix ];
    users = [ "user" ];
  };
}
