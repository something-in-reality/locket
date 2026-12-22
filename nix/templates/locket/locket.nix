# The options: `nix build github:something-in-reality/locket#options`.
{
  name = "example";

  # relay = "relay.example.org";
  # bucket.google-cloud = { account = "acme"; bucket = "bodies"; };

  # hosts.server = {
  #   platform = "x86_64-linux";
  #   roles = [ "database" "builder" "edge" ];
  #   modules = [ "base" ];
  #   users = [ "alice" ];
  # };

  # apps.site = {
  #   hosts = [ "server" ];
  #   hostnames = [ "example.org" ];
  #   connect."http/client" = [ "api.example.org" ];
  # };
}
