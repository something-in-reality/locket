# What a provider of accounts says, `lib.provider`'s second argument or its `provider.nix` among locket's own,
# as the outputs of its flake: its `component`, as an app's flake says it, whose `world.wit` is in the
# directory `source`, with the topics of a provider; and `provider`, what else a locket needs of it:
#
# - `account`, the module of the options of one account (nix/options/default.nix).
# - `zones`, whether its accounts are zones, which get the DNS records of the locket's names, and the addresses of its
#   hosts.
source:
said@{
  account,
  zones ? false,
  ...
}:
{
  component = {
    world = "${source}/world.wit";
    topics = {
      "locket.resource.v1" = "forever";
    }
    // (if zones then { "locket.status.v1" = "0s"; } else { });
  }
  // removeAttrs said [
    "account"
    "zones"
  ];
  provider = { inherit account zones; };
}
