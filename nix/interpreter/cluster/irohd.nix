# irohd: the machine's presence on the cluster network. Serves the log ALPN
# on the log host and tunnels the loopback socket everywhere else.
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
  irohd = {
    host = self;
    key = "/run/credentials/irohd.service/iroh.key";
    peers = lib.mapAttrsToList (name: host: {
      inherit name;
      endpoint = host.endpoint;
    }) peers;
  }
  // lib.optionalAttrs (config.cluster.relay_url != null) {
    relay = config.cluster.relay_url;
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
  };
  configFile = (pkgs.formats.toml { }).generate "irohd.toml" irohd;
in
{
  # The mesh's two doors: irohd's fixed QUIC socket and mDNS discovery.
  # Everything else stays closed; every protocol rides these.
  networking.firewall.allowedUDPPorts = [
    5353
    8012
  ];

  systemd.services.irohd = {
    description = "012 host daemon";
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    serviceConfig = {
      ExecStart = "${pkgs.irohd}/bin/irohd ${configFile}";
      DynamicUser = true;
      # The key is delivered root-owned outside the store; systemd
      # hands it to the service read-only.
      LoadCredential = "iroh.key:/var/lib/irohd/iroh.key";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
