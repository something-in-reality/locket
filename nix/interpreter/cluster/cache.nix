# The cache on every host's loopback: nix substitutes from the local carry,
# which irohd tunnels to the cache host — pull authorization is mesh
# membership. Trust is the cache's declared signing key; between standup's
# two passes (no key yet) no substituter is wired.
{
  lib,
  config,
  ...
}:
let
  addrs = import ./addrs.nix;
  cache = config.cluster.cache or null;
in
lib.mkIf (cache != null && cache.key or null != null) {
  nix.settings = {
    substituters = [ "http://${addrs.cache}/012" ];
    trusted-public-keys = [ cache.key ];
  };
}
