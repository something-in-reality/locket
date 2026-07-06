# palm: the operator tool, on the hosts the cluster names (`[cluster] palm`).
{
  pkgs,
  config,
  lib,
  ...
}:
{
  config = lib.mkIf (lib.elem config.networking.hostName (config.cluster.palm or [ ])) {
    # dosfstools + mtools: `palm enroll` builds the FAT enrollment medium.
    environment.systemPackages = [
      pkgs.palm
      pkgs.dosfstools
      pkgs.mtools
    ];
    # The enrollment session accepts on the fixed operator port.
    networking.firewall.allowedUDPPorts = [ 8013 ];
  };
}
