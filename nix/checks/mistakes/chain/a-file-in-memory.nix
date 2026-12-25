# A file that is not sealed among those that are.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      ../modules/memory
    ];
    users = [ "user" ];
  };
}
