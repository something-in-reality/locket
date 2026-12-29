{
  description = "A simulation that the reader starts and stops";
  inputs.locket.url = "github:something-in-reality/locket";
  outputs = inputs: inputs.locket.lib.mkApp { src = ./.; };
}
