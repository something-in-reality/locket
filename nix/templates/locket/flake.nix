{
  inputs.locket.url = "github:something-in-reality/locket";
  # An app is the input of the same name, placed by `apps.<name>` of `locket.nix`.
  # inputs.site = {
  #   url = "path:./site";
  #   inputs.locket.follows = "locket";
  # };

  outputs = inputs: inputs.locket.lib.outputs inputs;
}
