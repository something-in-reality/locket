# The locket of the test restore.nix: one host, whose events and backups are in a folder on its second disk.
{
  name = "restore";

  builder = "machine";
  database = "machine";
  storage = "file:///srv/locket";
  users = [ "user" ];

  hosts.machine = {
    platform = "aarch64-linux";
    modules = [ ./modules/state ];
  };
}
