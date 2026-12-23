# Two modules that place one file, sealed in the first alone.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      "one"
      "both"
    ];
    users = [ "user" ];
  };
}
