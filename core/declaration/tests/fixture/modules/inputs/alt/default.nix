{
  inputs.alt = "github:something-in-reality/alt";
  darwin = { inputs, ... }: { environment.variables.ALT_INPUT = if inputs ? alt then "1" else "0"; };
}
