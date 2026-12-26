{
  description = "Comments on the pages of a website";
  inputs.locket.url = "github:something-in-reality/locket";
  outputs = inputs: inputs.locket.lib.mkApp { src = ./.; };
}
