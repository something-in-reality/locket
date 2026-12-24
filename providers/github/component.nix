# `github`, on the builder's host.
{ config, lib, ... }:
{
  locket.components.github = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    topics."locket.resource.v1" = "forever";
  };
}
