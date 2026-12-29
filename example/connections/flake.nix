{
  description = "Counts how often each host has connected";
  inputs.locket.url = "github:something-in-reality/locket";
  outputs = inputs: inputs.locket.lib.mkApp { src = ./.; };
}
