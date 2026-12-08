# The flake's `lib`: what a locket's flake evaluates through, given `self`, locket's flake.
#
# `outputs` is the outputs of a locket's flake, whose `flake.nix` is
#
#   {
#     inputs.locket.url = "github:something-in-reality/locket";
#     outputs = inputs: inputs.locket.lib.outputs inputs;
#   }
#
# with any other input its modules or components take. Its one output, `locket`, is the function
# `deploy` applies to what `locket.toml` states (evaluate.nix).
{ self }:
{
  outputs = inputs: {
    locket = import ./evaluate.nix { inherit self inputs; };
  };
}
