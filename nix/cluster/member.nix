# 012-member: the machine's membership of the cluster — the iroh endpoint.
# Serves the log and database ALPNs on their hosts and tunnels the loopback
# sockets everywhere else. The config carries no name of this host: the
# daemon identifies itself in the roster by endpoint id.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  addrs = import ./addrs.nix;
  # Validation holds each service to one host today; head is the whole list.
  hostOf =
    service:
    if (config.cluster.${service} or null) != null then
      lib.head config.cluster.${service}.hosts
    else
      null;
  logHost = hostOf "log";
  databaseHost = hostOf "database";
  member = {
    key = "/run/credentials/012-member.service/iroh.key";
    # The full roster, this host included — the daemon finds itself by key.
    members = lib.mapAttrsToList (name: host: {
      inherit name;
      endpoint = host.endpoint;
    }) config.cluster.hosts;
  }
  // lib.optionalAttrs (config.cluster.relay != null) {
    relay = config.cluster.relay;
  }
  // lib.optionalAttrs (logHost != null) {
    log = {
      host = logHost;
      addr = addrs.log;
    };
  }
  // lib.optionalAttrs (databaseHost != null) {
    database = {
      host = databaseHost;
      addr = addrs.database;
    };
  };
  configFile = (pkgs.formats.toml { }).generate "012-member.toml" member;
in
{
  # The mesh's two doors: the fixed QUIC socket and mDNS discovery.
  # Everything else stays closed; every protocol rides these.
  networking.firewall.allowedUDPPorts = [
    5353
    8012
  ];

  systemd.services."012-member" = {
    description = "012 member (iroh mesh)";
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    serviceConfig = {
      ExecStart = "${pkgs.member}/bin/012-member ${configFile}";
      DynamicUser = true;
      # The key is delivered root-owned outside the store; systemd
      # hands it to the service read-only.
      LoadCredential = "iroh.key:/var/lib/012-member/iroh.key";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
