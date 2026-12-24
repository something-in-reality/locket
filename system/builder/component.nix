# `builder`, on the host that makes what is declared, as the providers of the accounts are.
{ config, lib, ... }:
{
  options.locket.builder.enable = lib.mkEnableOption "the builder of the locket, and the providers of its accounts";

  config.locket.components.builder = lib.mkIf config.locket.builder.enable {
    world = ./world.wit;
    topics."locket.resource.v1" = "forever";
  };
}
