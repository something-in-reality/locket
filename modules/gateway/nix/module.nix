# locket.gateway: the unit `gateway`, `locket-gateway` as its own user. The host that sets
# `locket.gateway.enable` is the edge: it implements every host's `locket.ingress`, read through
# `systems`, admits 80, 443 and each TCP ingress's port, and requires every ingress name. Every
# other host with a TCP ingress runs the forwarder, serving `locket/tcp/1` to the edge's unit. A
# port is one ingress's, or several's that each open with TLS under a name of their own, which the
# edge routes by the ClientHello's; 80 is the edge's, and 443 is shared by the HTTP names and such
# ingress. The program's configuration is `gateway::Config`, in JSON.
#
# `locket.gateway.relay` runs iroh's relay server, `iroh-relay`, on the edge, at the name of the
# locket's relay URL, `[locket] relay`: an ingress of the edge's own host on 443 by its ClientHello's
# name, without a PROXY header, to the relay's HTTPS port on the loopback, which takes its own
# certificate by ACME (TLS-ALPN-01); and its QUIC address discovery on UDP 7842, the port iroh's
# clients reach a relay's on.
{
  config,
  lib,
  options,
  pkgs,
  inputs,
  systems,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.gateway;
  inherit (config.locket) ingress;
  service = "locket-gateway";
  relay = cfg.relay;

  # The name of the locket's relay URL, `https://<name>/`, or null where it states none or another
  # form.
  stated = config.locket.membership.locket.relay or null;
  named = if stated == null then null else builtins.match "https://([^/:]+)/" stated;
  name = if named == null then null else lib.head named;
  # The relay's HTTPS port and captive portal on the loopback, and its QUIC address discovery's.
  https = 3443;
  portal = 3340;
  quic = 7842;
  relayConfig = (pkgs.formats.toml { }).generate "iroh-relay.toml" {
    http_bind_addr = "127.0.0.1:${toString portal}";
    enable_quic_addr_discovery = true;
    enable_metrics = false;
    tls = {
      https_bind_addr = "127.0.0.1:${toString https}";
      quic_bind_addr = "[::]:${toString quic}";
      hostname = name;
      cert_mode = "LetsEncrypt";
      cert_dir = "/var/lib/iroh-relay";
      inherit (relay) contact;
      prod_tls = true;
    };
  };

  # The hosts that set locket.gateway.enable; a darwin system has no such option.
  edges = lib.attrNames (
    lib.filterAttrs (_: system: system.config.locket.gateway.enable or false) systems
  );
  # Every host's ingress, by the host's name.
  offered = lib.mapAttrs (_: system: system.config.locket.ingress) systems;

  # The unit `gateway` of `host`, or the unit `unit` of `host`, as gateway::Backend reads it.
  backend = host: unit: { inherit host unit; };
  # `host`'s TCP ingress, each delivered by the unit `gateway` of `host`, or here for this host's.
  forwarded =
    host:
    map (
      tcp:
      {
        inherit (tcp)
          name
          port
          local
          implicit-tls
          proxy-protocol
          ;
      }
      // lib.optionalAttrs (host != config.locket.name) { forwarder = backend host "gateway"; }
    );

  configuration = lib.optionalAttrs (!cfg.enable) { edge = backend (lib.head edges) "gateway"; } // {
    http = lib.optionalAttrs cfg.enable (
      lib.concatMapAttrs (host: offer: lib.mapAttrs (_: http: backend host http.unit) offer.http) offered
    );
    tcp =
      if cfg.enable then
        lib.concatLists (lib.mapAttrsToList (host: offer: forwarded host offer.tcp) offered)
      else
        forwarded config.locket.name ingress.tcp;
  };
  runs = cfg.enable || (ingress.tcp != [ ] && edges != [ ]);

  # What claims each port of the edge: the redirect on 80, each host's HTTP names on 443, and each
  # TCP ingress, each with its names and whether it opens with TLS.
  claims = [
    {
      port = 80;
      by = "the gateway's redirect";
      names = [ ];
      implicit-tls = false;
    }
  ]
  ++ lib.mapAttrsToList (host: offer: {
    port = 443;
    by = "HTTP ingress of host `${host}`";
    names = lib.attrNames offer.http;
    implicit-tls = true;
  }) (lib.filterAttrs (_: offer: offer.http != { }) offered)
  ++ lib.concatLists (
    lib.mapAttrsToList (
      host:
      map (tcp: {
        inherit (tcp) port implicit-tls;
        by = "TCP ingress `${tcp.name}` of host `${host}`";
        names = [ tcp.name ];
      })
    ) (lib.mapAttrs (_: offer: offer.tcp) offered)
  );
  ports = lib.unique ([ 443 ] ++ map (claim: claim.port) claims);
  claimed = port: lib.filter (claim: claim.port == port) claims;

  # Whether the claims of `port` may share it: one claim, or all opening with TLS under names
  # none shares.
  shared =
    port:
    let
      on = claimed port;
    in
    lib.length on <= 1
    || (
      lib.all (claim: claim.implicit-tls) on && lib.allUnique (lib.concatMap (claim: claim.names) on)
    );

  # The definitions of a module other than this one that open `port`.
  others =
    port:
    lib.filter (
      definition: definition.file != toString ./module.nix && lib.elem port definition.value
    ) options.networking.firewall.allowedTCPPorts.definitionsWithLocations;

  # The HTTP ingress of this host whose unit does not serve `locket/http/1`.
  unserved = lib.filterAttrs (
    _: http:
    config.locket.units ? ${http.unit}
    && !lib.elem "locket/http/1" config.locket.units.${http.unit}.serves
  ) ingress.http;
in
{
  # The file `others` tells this module's definitions by.
  _file = ./module.nix;

  options.locket.gateway = {
    enable = lib.mkEnableOption "the locket's edge on this host, which implements every host's `locket.ingress`";
    package = mkOption {
      type = types.package;
      default = inputs.locket.packages.${pkgs.stdenv.hostPlatform.system}.locket-gateway;
      defaultText = lib.literalExpression "inputs.locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-gateway";
      description = "The package whose `locket-gateway` the unit `gateway` runs.";
    };
    relay = {
      enable = lib.mkEnableOption "the locket's iroh relay on the edge, at the name of `[locket] relay`";
      contact = mkOption {
        type = types.str;
        example = "admin@example.org";
        description = "The email address Let's Encrypt holds for the relay's certificate.";
      };
      package = lib.mkPackageOption pkgs "iroh-relay" { };
    };
  };

  config = lib.mkMerge [
    {
      assertions = lib.mapAttrsToList (name: http: {
        assertion = false;
        message = "unit `${http.unit}` of ingress `${name}` does not serve `locket/http/1`\nhelp: add it to `locket.units.${http.unit}.serves`";
      }) unserved;
    }

    (lib.mkIf cfg.enable {
      locket.ingress.controller = "gateway";
      networking.firewall.allowedTCPPorts = ports;
      locket.requires.names = lib.unique (
        lib.concatMap (offer: lib.attrNames offer.http ++ map (tcp: tcp.name) offer.tcp) (
          lib.attrValues offered
        )
      );
      assertions = [
        {
          assertion = lib.length edges == 1;
          message = "duplicate gateway on hosts ${
            lib.concatMapStringsSep " and " (host: "`${host}`") edges
          }\nhelp: set `locket.gateway.enable` on one host";
        }
      ]
      ++ map (port: {
        assertion = others port == [ ];
        message = "duplicate port ${toString port} on gateway host `${config.locket.name}`, opened by `${(lib.head (others port)).file}`\nhelp: open no port the gateway serves";
      }) ports
      ++ map (port: {
        assertion = shared port;
        message = "port ${toString port} claimed by ${
          lib.concatMapStringsSep " and " (claim: claim.by) (claimed port)
        }\nhelp: set `implicit-tls` and a name of its own on each ingress sharing a port";
      }) ports;
    })

    (lib.mkIf relay.enable {
      locket.ingress.tcp = lib.optional (name != null) {
        inherit name;
        port = 443;
        local = https;
        implicit-tls = true;
        proxy-protocol = false;
      };
      networking.firewall.allowedUDPPorts = [ quic ];
      assertions = [
        {
          assertion = cfg.enable;
          message = "relay on host `${config.locket.name}`, which is not the gateway\nhelp: set `locket.gateway.relay.enable` on the host that sets `locket.gateway.enable`";
        }
        {
          assertion = name != null;
          message = "relay URL ${
            if stated == null then "missing" else "`${stated}` not of the form `https://<name>/`"
          } in locket's `[locket] relay`\nhelp: state `relay = \"https://relay.<domain>\"` under `[locket]`";
        }
      ];
      users.users.iroh-relay = {
        isSystemUser = true;
        group = "iroh-relay";
      };
      users.groups.iroh-relay = { };
      systemd.services.iroh-relay = {
        description = "locket's iroh relay";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        startLimitIntervalSec = 0;
        serviceConfig = {
          ExecStart = "${lib.getExe' relay.package "iroh-relay"} --config-path ${relayConfig}";
          User = "iroh-relay";
          Group = "iroh-relay";
          StateDirectory = "iroh-relay";
          StateDirectoryMode = "0700";
          Restart = "always";
          RestartSec = "5s";
          CapabilityBoundingSet = "";
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectClock = true;
          ProtectHostname = true;
          ProtectProc = "invisible";
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
            "AF_UNIX"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
            "~@resources"
          ];
          UMask = "0077";
        };
      };
    })

    (lib.mkIf runs {
      locket.units.gateway = {
        inherit service;
        serves = lib.optional (!cfg.enable) "locket/tcp/1";
      };
      users.users.${service} = {
        isSystemUser = true;
        group = service;
      };
      users.groups.${service} = { };
      systemd.services.${service} = {
        description = "locket's gateway";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        startLimitIntervalSec = 0;
        serviceConfig = {
          ExecStart = "${lib.getExe' cfg.package "locket-gateway"} ${pkgs.writeText "locket-gateway.json" (builtins.toJSON configuration)}";
          User = service;
          Group = service;
          StateDirectory = service;
          StateDirectoryMode = "0700";
          Restart = "always";
          RestartSec = "5s";
          # The edge binds its ports below 1024 itself, from its configuration; nothing else.
          AmbientCapabilities = lib.optionals cfg.enable [ "CAP_NET_BIND_SERVICE" ];
          CapabilityBoundingSet = if cfg.enable then "CAP_NET_BIND_SERVICE" else "";
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectClock = true;
          ProtectHostname = true;
          ProtectProc = "invisible";
          # iroh reads the host's interfaces and routes over netlink.
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
            "AF_UNIX"
            "AF_NETLINK"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
            "~@resources"
          ];
          UMask = "0077";
        };
      };
    })
  ];
}
