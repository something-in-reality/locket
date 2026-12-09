{
  inputs.locket.url = "github:something-in-reality/locket";
  outputs = inputs: inputs.locket.lib.outputs inputs;
}
