# `hypervisor`, on each Mac, and the app Hypervisor, whose program it runs, where the Mac has a primary user, whose
# guests they are.
{ self }:
{ config, lib, ... }:
{
  imports = [ self.inputs.hypervisor.darwinModules.default ];

  locket.components.hypervisor = {
    world = ./world.wit;
    memory = "256 MiB";
  };

  services.hypervisor.enable = lib.mkDefault (config.system.primaryUser != null);
  launchd.daemons.locket.path = lib.mkIf config.services.hypervisor.enable [
    (dirOf config.services.hypervisor.command)
  ];
}
