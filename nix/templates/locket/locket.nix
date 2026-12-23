# The options: `nix build github:something-in-reality/locket#options`.
#
# Each host is a file `hosts/<host>.nix`, such as `hosts/server.nix`:
#
#   {
#     platform = "x86_64-linux";
#     modules = [ "base" ];
#     users = [ "alice" ];
#   }
#
# Each vendor's accounts are a file `accounts/<vendor>.nix`.
{
  name = "example";

  # builder = "server";
  # database = "server";
  # proxy = "server";

  # relay = "relay.example.org";

  # apps.site = {
  #   host = "server";
  #   hostnames = [ "example.org" ];
  # };
}
