# `cloudflare`, on the builder's host.
{ config, lib, ... }:
{
  locket.components.cloudflare = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    topics = {
      "locket.resource.v1" = "forever";
      "locket.status.v1" = "0s";
    };
    zones = true;
  };
}
