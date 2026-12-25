# Two modules that place one file.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      ../modules/one
      ../modules/plain
    ];
    users = [ "user" ];
  };
}
