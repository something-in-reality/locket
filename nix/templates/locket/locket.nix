# The options: `nix build github:something-in-reality/locket#options`.
{
  name = "example";
  users = [ "user" ];

  # hosts.server = {
  #   platform = "x86_64-linux";
  #   modules = [ ./modules/base ];
  # };

  # builder = "server";
  # database = "server";
  # storage = "file:///srv/locket"; # or a bucket, "gs://example"
  # proxy = "server";

  # relay = "relay.example.org";

  # Each provider's accounts are a folder: `default.nix`, their settings, and `token.secret`.
  # accounts.cloudflare = ./accounts/cloudflare;

  # apps.site = {
  #   hosts = [ "server" ];
  #   hostnames = [ "example.org" ];
  # };
}
