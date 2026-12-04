# A NixOS host's system from its configuration: system.stateVersion; its users, normal users
# with homes; its name, set through systemd-sysctl so a host converged from the base system runs
# under it; the firewall admitting the UDP port its endpoint binds, so a peer's first packet
# reaches it with no relay; and on aarch64 the PL011 serial port as a console, as a Compute Engine
# instance has.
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
