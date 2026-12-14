# The locket `two` of the fixture chain, which repeats the name of its file: exeter, whose name
# `one` also has.
{
  name = "two";

  hosts.exeter = {
    platform = "x86_64-linux";
    roles = [ "database" ];
    modules = [ ];
    users = [ ];
  };
}
