# What a NixOS host is of its configuration: its release, system.stateVersion; its users, normal
# users with homes; its name, which the kernel takes from systemd-sysctl, so a host converged from
# the base system runs under its name; the UDP port its endpoint binds, which the firewall admits so
# a peer's first packet reaches it with no relay, and so a host's required ports hold it; and on
# Arm the PL011 serial port as a console where the machine has one, as a Compute Engine instance
# does.
{ config, lib, ... }:
let
  cfg = config.locket;
in
{
  system.stateVersion = cfg.state-version;
  users.users = lib.genAttrs cfg.users (_: {
    isNormalUser = lib.mkDefault true;
  });
  boot.kernel.sysctl."kernel.hostname" = lib.mkIf (cfg.name != null) cfg.name;
  networking.firewall.allowedUDPPorts = [ cfg.port ];
  boot.kernelParams = lib.mkIf (lib.hasPrefix "aarch64-" cfg.system) [ "console=ttyAMA0,115200" ];
}
