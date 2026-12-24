# `cloudflare`, on the builder's host.
{ config, lib, ... }:
{
  locket.components.cloudflare = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    zones = true;
  };
}
