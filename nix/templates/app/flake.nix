{
  inputs.locket.url = "github:something-in-reality/locket";

  outputs = inputs: inputs.locket.lib.app inputs;
}
