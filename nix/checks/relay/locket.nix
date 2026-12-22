# A locket with a relay, which its edge, `york`, serves, and not its other host, `acomb`.
{
  name = "relay";
  relay = "relay.example.org";

  edge = "york";

  # Its user has no configuration of their own.
  hosts.acomb = {
    platform = "x86_64-linux";
    users = [ "alice" ];
  };
  hosts.york.platform = "x86_64-linux";
}
