# What a NixOS system of the configuration `config` boots, as its bootspec and its fstab have it, from
# which a host tells whether it restarts for the system before anything is built.
{ config, lib }:
let
  inherit (config.system.boot.loader) kernelFile initrdFile;
in
{
  kernel =
    if config.boot.kernel.enable then "${config.boot.kernelPackages.kernel}/${kernelFile}" else null;
  initrd =
    if config.boot.initrd.enable then "${config.system.build.initialRamdisk}/${initrdFile}" else null;
  inherit (config.boot) kernelParams;
  fstab = config.environment.etc.fstab.text;
}
