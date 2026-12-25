# What a provider of accounts says, `lib.provider`'s second argument or its `provider.nix` among locket's own,
# as the outputs of its flake: its `component`, as an app's flake says it, with the topics of a provider, and
# the world of `world.wit` in the directory `source`; and `provider`, what else a locket needs of it:
#
# - `account`, the module of the options of one account (nix/options/default.nix).
# - `zones`, whether its accounts are zones, which get the DNS records of the locket's names, and the addresses of its
#   hosts.
lib: source:
said@{
  account,
  zones ? false,
  ...
}:
{
  component = {
    world = import ./world.nix lib "${source}/world.wit";
    topics = {
      "locket.resource.v1" = "forever";
    }
    // (if zones then { "locket.status.v1" = "0s"; } else { })
    // said.topics or { };
  }
  // removeAttrs said [
    "account"
    "topics"
    "zones"
  ];
  provider = { inherit account zones; };
}
