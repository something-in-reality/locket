# A Mac of the locket: the app Hypervisor, whose program the component `hypervisor` runs, where the Mac has a
# primary user, whose guests they are. `inputs` are those of locket's flake.
inputs:
{ config, lib, ... }:
{
  imports = [ inputs.hypervisor.darwinModules.default ];

  services.hypervisor.enable = lib.mkDefault (config.system.primaryUser != null);
  launchd.daemons.locket.path = lib.mkIf config.services.hypervisor.enable [
    (dirOf config.services.hypervisor.command)
  ];
}
