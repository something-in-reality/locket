# The locket of the tests of switching.nix: one host, which is the database, and the builder of
# its own platform.
{
  name = "switching";

  builder = "machine";
  database = "machine";

  hosts.machine.platform = "aarch64-linux";
}
