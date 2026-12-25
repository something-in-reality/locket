{
  inputs.locket.url = "github:something-in-reality/locket";

  # What the provider is, beside its code and its `world.wit`: the options of an account.
  outputs =
    inputs:
    inputs.locket.lib.provider inputs {
      account = ./account.nix;
    };
}
