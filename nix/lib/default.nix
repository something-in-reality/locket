# The flake's `lib`: what a locket's flake evaluates through, given `self`, locket's flake.
#
# `outputs` is the outputs of a locket's flake, whose `flake.nix` is
#
#   {
#     inputs.locket.url = "github:something-in-reality/locket";
#     outputs = inputs: inputs.locket.lib.outputs inputs;
#   }
#
# with an input for each component `locket.toml` names as a `source`, and any other its modules
# take. Its one output, `locket`, holds the two functions `deploy` applies to what `locket.toml`
# states and what each component's `component.toml` grants (evaluate.nix).
{ self }:
{
  outputs = inputs: {
    locket = import ./evaluate.nix { inherit self inputs; };
  };
}
