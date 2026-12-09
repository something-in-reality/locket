# The flake's `lib`, given `self`, locket's flake: `outputs`, the function a locket's `flake.nix`
# applies to its inputs, whose value is the locket's flake's outputs (outputs.nix).
{ self }:
{
  outputs = import ./outputs.nix { inherit self; };
}
