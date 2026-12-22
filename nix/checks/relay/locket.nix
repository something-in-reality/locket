# A locket with a relay, which its edge, `york`, serves, and not its other host, `acomb`.
{
  name = "relay";
  relay = "relay.example.org";

  edge = "york";

  hosts.acomb.platform = "x86_64-linux";
  hosts.york.platform = "x86_64-linux";
}
