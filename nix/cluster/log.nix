# 012-log: the cluster's event log, an Iggy broker on the host the cluster
# names, bound to loopback. 012-network fronts it on the log ALPN, so peers
# reach it over the encrypted network; the root password is a seed-derived
# leaf delivered as /var/lib/secrets/log-env — never declared, never stock.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  addr = (import ./addrs.nix).log;
  log = config.cluster.log or null;
in
lib.mkIf (log != null && lib.elem config.networking.hostName log.hosts) {
  systemd.services."012-log" = {
    description = "012 log (Iggy broker)";
    wantedBy = [ "multi-user.target" ];
    environment = {
      IGGY_TCP_ADDRESS = addr;
      IGGY_TCP_ENABLED = "true";
      IGGY_HTTP_ENABLED = "false";
      IGGY_QUIC_ENABLED = "false";
      IGGY_SYSTEM_PATH = "/var/lib/012-log";
      IGGY_ROOT_USERNAME = "iggy";
    };
    serviceConfig = {
      ExecStart = "${pkgs.iggy-server}/bin/iggy-server";
      EnvironmentFile = "/var/lib/secrets/log-env";
      DynamicUser = true;
      StateDirectory = "012-log";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
