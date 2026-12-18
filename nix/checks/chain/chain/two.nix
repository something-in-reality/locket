# The locket `two` of the fixture chain: leeds.
{
  name = "two";

  hosts.leeds = {
    platform = "x86_64-linux";
    roles = [ "database" ];
    modules = [ ];
    users = [ ];
  };
}
