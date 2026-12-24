{
  inputs.locket.url = "github:something-in-reality/locket";

  # What the app is, beside its code and its `world.wit`: its memory, its settings and its topics.
  outputs =
    inputs:
    inputs.locket.lib.app inputs {
      name = "app";
      settings.greeting = "hello";
    };
}
