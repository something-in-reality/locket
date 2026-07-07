# 012-network: the machine's presence on the cluster network. Serves the
# log, cache, and database ALPNs on their hosts and tunnels the loopback
# sockets everywhere else.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  addrs = import ./addrs.nix;
  self = config.networking.hostName;
  peers = lib.filterAttrs (name: _: name != self) config.cluster.hosts;
  logHost = config.cluster.log or null;
  cacheHost = (config.cluster.cache or { }).host or null;
  databaseHost = config.cluster.relation or null;
  network = {
    host = self;
    key = "/run/credentials/012-network.service/iroh.key";
    peers = lib.mapAttrsToList (name: host: {
      inherit name;
      endpoint = host.endpoint;
    }) peers;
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
  // lib.optionalAttrs (cacheHost != null) {
    cache = {
      host = cacheHost;
      addr = addrs.cache;
    };
  }
  // lib.optionalAttrs (databaseHost != null) {
    database = {
      host = databaseHost;
      addr = addrs.database;
    };
  };
  configFile = (pkgs.formats.toml { }).generate "012-network.toml" network;
in
{
  # The mesh's two doors: the fixed QUIC socket and mDNS discovery.
  # Everything else stays closed; every protocol rides these.
  networking.firewall.allowedUDPPorts = [
    5353
    8012
  ];

  systemd.services."012-network" = {
    description = "012 network (iroh mesh)";
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    serviceConfig = {
      ExecStart = "${pkgs.network}/bin/012-network ${configFile}";
      DynamicUser = true;
      # The key is delivered root-owned outside the store; systemd
      # hands it to the service read-only.
      LoadCredential = "iroh.key:/var/lib/012-network/iroh.key";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
