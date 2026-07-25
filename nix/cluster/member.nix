# 012-member: the machine's membership of the cluster — one daemon owning
# the iroh endpoint and the roles the lock names: serve the log and database
# ALPNs at their homes, host the placed apps, consume deploy instructions
# and switch the system, build on the builder host, accept pushed secrets.
# No loopback carry anywhere — services are dialed over the mesh by name.
# The config carries no name of this host: the daemon identifies itself in
# the roster by endpoint id.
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
  # The builder table's declared ceiling, on builder hosts only — the lock's
  # verbatim systemd size, rendered below as the unit's MemoryMax.
  buildMemory =
    let
      builder = config.cluster.builder or null;
    in
    if builder != null && lib.elem config.networking.hostName builder.hosts then
      builder.memory or null
    else
      null;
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
  }
  // lib.optionalAttrs (config.cluster.builder or null != null) {
    builder = {
      inherit (config.cluster.builder) hosts;
    };
  }
  # The object service, verbatim from the lock: the durable holders and the
  # grace window GC honors. A member finding its name in hosts replicates
  # every rooted blob eagerly.
  // lib.optionalAttrs (config.cluster.object or null != null) {
    object = {
      inherit (config.cluster.object) hosts;
      grace_days = config.cluster.object."grace-days";
    };
  }
  # Placement, verbatim: every app with its hosts. The daemon filters by its
  # roster-derived name, never the hostname.
  // lib.optionalAttrs (config.cluster.apps or { } != { }) {
    apps = lib.mapAttrsToList (name: app: {
      inherit name;
      inherit (app) hosts;
    }) config.cluster.apps;
  }
  # The lock-distributed trust for pushed secrets: bundles that don't
  # verify against it are refused before a byte is parsed.
  // lib.optionalAttrs (config.cluster.deliver_key or null != null) {
    deliver_key = config.cluster.deliver_key;
  };
  configFile = (pkgs.formats.toml { }).generate "012-member.toml" member;
in
{
  # Every member trusts the cluster's closure signing key — a lock fact,
  # minted by the builder at build, verified by nix at substitution.
  nix.settings.trusted-public-keys = lib.optional (
    config.cluster.signing_key or null != null
  ) config.cluster.signing_key;

  # Every member substitutes through its own daemon's loopback face —
  # closures cross the mesh as blobs, never HTTP. `extra-` keeps nix's
  # default caches: the face's priority (41) sits below cache.nixos.org
  # (40), so public paths stay public and cluster closures come from here.
  # The face exists exactly when closure facts flow: a log.
  nix.settings.extra-substituters = lib.optional (logHost != null) "http://127.0.0.1:8090";

  # The mesh's two doors: the fixed QUIC socket and mDNS discovery.
  # Everything else stays closed; every protocol rides these.
  networking.firewall.allowedUDPPorts = [
    5353
    8012
  ];

  # Root, no sandbox: converging is switching the system, delivering is
  # writing at real paths. The log connection is resilient, so no ordering
  # on the broker.
  systemd.services."012-member" = {
    description = "012 member";
    wantedBy = [ "multi-user.target" ];
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    path = [
      pkgs.nix
      config.nix.package
    ];
    serviceConfig = {
      ExecStart = "${pkgs.member}/bin/012-member ${configFile}";
      # The key is delivered root-owned outside the store; systemd
      # hands it to the service read-only.
      LoadCredential = "iroh.key:/var/lib/012-member/iroh.key";
      Restart = "on-failure";
      RestartSec = 5;
    }
    # The builder's nix children live in this cgroup, so the declared
    # ceiling makes an over-hungry compile a failed build, never a lost
    # machine. Verbatim systemd syntax — no derived MemoryHigh.
    // lib.optionalAttrs (buildMemory != null) { MemoryMax = buildMemory; };
  };
}
