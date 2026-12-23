# A locket with a relay, which its proxy, `proxy`, serves, and not its other host, `other`.
{
  name = "relay";
  relay = "relay.example.org";

  proxy = "proxy";

  # Its user has no configuration of their own.
  hosts.other = {
    platform = "x86_64-linux";
    users = [ "user" ];
  };
  hosts.proxy.platform = "x86_64-linux";
}
