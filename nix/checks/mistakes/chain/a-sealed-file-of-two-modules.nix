# Two modules that place one sealed file.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      ../modules/one
      ../modules/sealed
    ];
    users = [ "user" ];
  };
}
