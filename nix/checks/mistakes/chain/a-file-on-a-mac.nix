# A file that a Mac has no place for.
{
  hosts.server = {
    platform = "aarch64-darwin";
    modules = [
      ../modules/mac
    ];
    users = [ "user" ];
  };
}
