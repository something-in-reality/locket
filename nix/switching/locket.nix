# The locket of the tests of switching.nix: one host, which is the database, and the builder of
# its own platform.
{
  name = "switching";

  hosts.machine = {
    platform = "aarch64-linux";
    roles = [
      "database"
      "builder"
    ];
  };
}
