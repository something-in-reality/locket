# The cluster's log: an Iggy broker on the host the cluster names, bound to
# loopback. irohd fronts it on the log ALPN, so peers reach it over the
# encrypted network; the iggy/iggy root credentials are safe because the TCP
# port never leaves 127.0.0.1.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  addr = (import ./addrs.nix).log;
in
lib.mkIf (config.cluster.log or null == config.networking.hostName) {
  systemd.services.iggy = {
    description = "012 log (Iggy broker)";
    wantedBy = [ "multi-user.target" ];
    environment = {
      IGGY_TCP_ADDRESS = addr;
      IGGY_TCP_ENABLED = "true";
      IGGY_HTTP_ENABLED = "false";
      IGGY_QUIC_ENABLED = "false";
      IGGY_SYSTEM_PATH = "/var/lib/iggy";
      IGGY_ROOT_USERNAME = "iggy";
      IGGY_ROOT_PASSWORD = "iggy";
    };
    serviceConfig = {
      ExecStart = "${pkgs.iggy-server}/bin/iggy-server";
      DynamicUser = true;
      StateDirectory = "iggy";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
