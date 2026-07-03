# palm: the operator tool, on the hosts the cluster names (`[cluster] palm`).
{
  pkgs,
  config,
  lib,
  ...
}:
{
  config = lib.mkIf (lib.elem config.networking.hostName (config.cluster.palm or [ ])) {
    environment.systemPackages = [ pkgs.palm ];
  };
}
