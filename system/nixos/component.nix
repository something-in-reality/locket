# `nixos`, on each NixOS host.
{
  locket.components.nixos = {
    world = ./world.wit;
    # The confirm timeout in seconds, after which an unconfirmed switch rolls back, and an unconfirmed boot
    # (`locket-boot-check`) restarts the host.
    settings.confirm-timeout = "600";
  };
}
