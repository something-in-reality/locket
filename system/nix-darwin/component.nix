# `nix-darwin`, on each Mac.
{
  locket.components.nix-darwin = {
    world = ./world.wit;
    topics = {
      "locket.resource.v1" = "forever";
      "locket.failure.v1" = "30 days";
      "locket.backup.v1" = "30 days";
    };
  };
}
