# Two modules that place one file.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      "one"
      "plain"
    ];
    users = [ "user" ];
  };
}
