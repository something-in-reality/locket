{
  description = "Sends an email when a host has returned to its previous system";
  inputs.locket.url = "github:something-in-reality/locket/0.6";
  outputs = inputs: inputs.locket.lib.mkApp { src = ./.; };
}
