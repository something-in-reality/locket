# The binary cache the builder substitutes from, in place of cache.nixos.org: the cluster test's
# node `cache`, which signs nothing.
{
  nixos =
    { lib, ... }:
    {
      nix.settings = {
        substituters = lib.mkForce [ "http://192.168.1.3:5000" ];
        require-sigs = false;
      };
    };
}
