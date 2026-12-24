# The locket of the tests of switching.nix: one host, which is the database and the builder, and one
# user of it, who deploys.
{
  name = "switching";

  builder = "machine";
  database = "machine";
  storage = "file:///srv/locket";

  hosts.machine = {
    platform = "aarch64-linux";
    users = [ "user" ];
  };
}
