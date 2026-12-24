# `google-cloud`, on the builder's host.
{ config, lib, ... }:
{
  locket.components.google-cloud = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    memory = "256 MiB";
  };
}
