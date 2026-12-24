# `nixos`, on each NixOS host.
{
  locket.components.nixos = {
    world = ./world.wit;
    topics = {
      "locket.resource.v1" = "forever";
      "locket.failure.v1" = "30 days";
      "locket.backup.v1" = "30 days";
    };
    # The confirm timeout in seconds, after which an unconfirmed switch rolls back, and an unconfirmed boot
    # (`locket-boot-check`) restarts the host.
    settings.confirm-timeout = "600";
  };
}
