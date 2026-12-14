# The locket `one` of the fixture chain, with a relay: exeter, whose name `two` also has, and york.
{
  relay = "relay.example.org";

  hosts.exeter = {
    platform = "x86_64-linux";
    roles = [ "database" ];
    modules = [ ];
    users = [ ];
  };

  hosts.york = {
    platform = "x86_64-linux";
    roles = [ "database" ];
    modules = [ ];
    users = [ ];
  };
}
