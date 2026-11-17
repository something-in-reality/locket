# build's flake outputs: `lib.compose`, which the belmont a declaration pins evaluates for each of
# its hosts.
{ self, ... }:
{
  flake.lib.compose = import ./compose.nix { inherit self; };
}
