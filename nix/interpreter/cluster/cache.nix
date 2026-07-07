# The cluster's nix cache (attic), loopback-bound on the host the cluster
# names; network fronts it on the cache ALPN and every member substitutes
# through its local carry. Every credential it reads is seed-derived and
# delivered — the env file by palm, the signing keypair pushed by palm's
# ensure step. Trust is the lock's derived signing key.
{
  lib,
  config,
  ...
}:
let
  addrs = import ./addrs.nix;
  cache = config.cluster.cache or null;
in
lib.mkIf (cache != null) (
  lib.mkMerge [
    {
      nix.settings = {
        substituters = [ "http://${addrs.cache}/012" ];
        trusted-public-keys = [ cache.key ];
        # A dead cache degrades to building from source in seconds.
        fallback = true;
        connect-timeout = 5;
      };
    }
    (lib.mkIf (cache.host == config.networking.hostName) {
      # The nixpkgs module owns the unit name; the alias answers to the 012-
      # role every other service carries, without forking the module.
      systemd.services.atticd.aliases = [ "012-cache.service" ];
      services.atticd = {
        enable = true;
        environmentFile = "/var/lib/secrets/attic-env";
        settings = {
          listen = "127.0.0.1:8090";
        };
      };
    })
  ]
)
