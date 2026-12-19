# A locket with a relay and two NixOS edges, `acomb` and `york`, of which `acomb` serves the relay.
{
  name = "relay";
  relay = "relay.example.org";

  hosts.acomb = {
    platform = "x86_64-linux";
    roles = [ "edge" ];
  };

  hosts.york = {
    platform = "x86_64-linux";
    roles = [ "edge" ];
  };
}
