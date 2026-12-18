# The locket `one` of the fixture chain, with a relay: york.
{
  name = "one";
  relay = "relay.example.org";

  hosts.york = {
    platform = "x86_64-linux";
    roles = [ "database" ];
    modules = [ ];
    users = [ ];
  };
}
