# build's flake outputs: `lib.compose`, which every build evaluates from the tree of the belmont
# revision a cluster's lock pins.
{ self, ... }:
{
  flake.lib.compose = import ./compose.nix { inherit self; };
}
