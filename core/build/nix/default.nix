# The flake's `lib`, what a locket's generated flake calls: `outputs`, which composes each host of
# the flake's tree with `compose` and evaluates the locket's own requirements with `locket`; and
# `modules`, the NixOS and darwin modules of a directory of locket modules.
{ self }:
{
  compose = import ./compose.nix { inherit self; };
  locket = import ./locket.nix;
  modules = import ./modules.nix;
  outputs = import ./outputs.nix { inherit self; };
}
