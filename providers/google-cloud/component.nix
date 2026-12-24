# `google-cloud`, on the builder's host.
{ config, lib, ... }:
{
  locket.components.google-cloud = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    topics."locket.resource.v1" = "forever";
    memory = "256 MiB";
  };
}
