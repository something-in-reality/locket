# `hypervisor`, on each Mac of the locket that has a user, whose guests they are, and the app Hypervisor on one that a
# host of the locket is a guest of. The component runs without the app too, as it deletes the last guest.
{ self }:
{ config, lib, ... }:
{
  imports = [ self.inputs.hypervisor.darwinModules.default ];

  options.locket.hypervisor.enable = lib.mkEnableOption "the app Hypervisor, for the hosts of the locket that are guests of this Mac";

  config = lib.mkIf (config.services.locket.enable && config.system.primaryUser != null) {
    locket.components.hypervisor = {
      world = ./world.wit;
      topics."locket.resource.v2" = "forever";
      memory = "256 MiB";
    };

    services.hypervisor.enable = lib.mkIf config.locket.hypervisor.enable (lib.mkDefault true);
    launchd.daemons.locket.path = [ (dirOf config.services.hypervisor.command) ];
  };
}
