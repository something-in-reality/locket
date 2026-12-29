{
  description = "A forecast with an assumption that the reader changes";
  inputs.locket.url = "github:something-in-reality/locket";
  outputs = inputs: inputs.locket.lib.mkApp { src = ./.; };
}
