# The gateway, the locket's public edge, and the listeners it serves. `locket.listeners` states
# each service of a host the gateway reaches over TCP; locket.ingress is what the host's process
# reads of it, composed into locket.process: the host's own listeners, and on the host the
# `gateway` role names, its process's `gateway` (protocol::process::Gateway) with every host's.
# The gateway's host opens TCP 80, 443 and each listener's port, which no other module opens, and
# answers to each app `domain` and each listener's name, its `locket.names`. A port is one
# service's, or several's that each open with TLS under a name of their own, as the gateway
# routes them by the ClientHello's; port 80 is the gateway's, and port 443 its apps' and such
# services'.
{ configuration, systems }:
{
  config,
  lib,
  options,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  gateway = configuration.process.gateway or null;

  # Every host's listeners, by the host's name.
  listeners = lib.filterAttrs (_: listeners: listeners != [ ]) (
    lib.mapAttrs (_: system: system.config.locket.listeners or [ ]) systems
  );

  # The hosts whose process serves the gateway.
  gateways = lib.attrNames (
    lib.filterAttrs (_: system: (system.config.locket.process or { }) ? gateway) systems
  );

  # What claims each port of the gateway: a listener of a host, its names, and whether it opens
  # with TLS; the gateway itself on port 80, and on port 443 for its apps' domains.
  claims = [
    {
      port = 80;
      by = "the gateway";
      names = [ ];
      implicit-tls = false;
    }
    {
      port = 443;
      by = "the gateway's apps";
      names = lib.attrNames gateway.routes;
      implicit-tls = true;
    }
  ]
  ++ lib.concatLists (
    lib.mapAttrsToList (
      host:
      map (listener: {
        inherit (listener) port implicit-tls;
        by = "listener `${listener.name}` of host `${host}`";
        names = [ listener.name ];
      })
    ) listeners
  );
  ports = lib.unique (map (claim: claim.port) claims);
  claimed = port: lib.filter (claim: claim.port == port) claims;

  # Whether the claims of `port` may share it: one claim, or all opening with TLS under names
  # none shares.
  shared =
    port:
    let
      on = claimed port;
      names = lib.concatMap (claim: claim.names) on;
    in
    lib.length on == 1 || (lib.all (claim: claim.implicit-tls) on && lib.allUnique names);

  # The listener names that are also an app's domain.
  domains = lib.intersectLists (lib.attrNames gateway.routes) (
    lib.concatMap (map (listener: listener.name)) (lib.attrValues listeners)
  );

  # The definitions of a module other than this one that open `port`.
  others =
    port:
    lib.filter (
      definition: definition.file != toString ./gateway.nix && lib.elem port definition.value
    ) options.networking.firewall.allowedTCPPorts.definitionsWithLocations;
in
{
  # The file `others` tells this module's definitions by, which its import as a function's
  # result would not name.
  _file = ./gateway.nix;

  options.locket = {
    listeners = mkOption {
      type = types.listOf (
        types.submodule {
          options = {
            name = mkOption {
              type = types.str;
              example = "mail.example.com";
              description = "The name clients reach the service at, an address record of the gateway's host.";
            };
            port = mkOption {
              type = types.port;
              example = 993;
              description = "The gateway's port the service is reached on.";
            };
            local = mkOption {
              type = types.port;
              example = 10993;
              description = "The port the service listens on at the host's loopback address, 127.0.0.1.";
            };
            implicit-tls = mkOption {
              type = types.bool;
              default = false;
              description = "Whether a connection opens with TLS, which the service terminates; the gateway then routes it by the name its ClientHello asks for.";
            };
          };
        }
      );
      default = [ ];
      example = [
        {
          name = "mail.example.com";
          port = 25;
          local = 10025;
        }
        {
          name = "mail.example.com";
          port = 993;
          local = 10993;
          implicit-tls = true;
        }
      ];
      description = ''
        The host's services the locket's gateway reaches over TCP, the host `[roles] gateway`
        names in the locket's file. The gateway opens each listener's `port`, answers to its
        `name`, and forwards each connection, over iroh when the service is on another host, to
        `local` on the loopback address, behind a PROXY protocol version 2 header that names the
        client's address, the gateway's port and, as its authority (`PP2_TYPE_AUTHORITY`), the
        listener's name; the service trusts that header from 127.0.0.1.

        A port is one listener's, or several's that each set `implicit-tls` under a name of their
        own; port 80 is the gateway's, and port 443 is shared with its apps' domains. A listener
        whose name is an app's domain, or in a locket with no gateway, fails evaluation.
      '';
    };
    ingress = mkOption {
      type = types.attrsOf types.anything;
      readOnly = true;
      internal = true;
      description = "What the host's process reads of the gateway: `listeners`, the host's own, and on the gateway's host `gateway`, its configuration's with every host's listeners.";
    };
  };

  config = lib.mkMerge [
    {
      locket.ingress =
        lib.optionalAttrs (cfg.listeners != [ ]) { inherit (cfg) listeners; }
        // lib.optionalAttrs (gateway != null) {
          gateway = gateway // {
            inherit listeners;
          };
        };
      assertions = map (listener: {
        assertion = gateways != [ ];
        message = "missing role `gateway` for listener `${listener.name}` on host `${cfg.name}`\nhelp: the gateway is the locket's public edge, a cloud host its file names in `[roles] gateway`, which serves each listener's port";
      }) cfg.listeners;
    }
    (lib.mkIf (gateway != null) {
      networking.firewall.allowedTCPPorts = ports;
      locket.names = lib.unique (
        lib.attrNames gateway.routes
        ++ lib.concatMap (map (listener: listener.name)) (lib.attrValues listeners)
      );
      assertions =
        map (port: {
          assertion = others port == [ ];
          message = "duplicate port ${toString port} on gateway host `${cfg.name}`, opened by `${(lib.head (others port)).file}`\nhelp: the gateway opens each port it serves, which no other module opens";
        }) ports
        ++ map (port: {
          assertion = shared port;
          message = "port ${toString port} claimed by ${
            lib.concatMapStringsSep " and " (claim: claim.by) (claimed port)
          }\nhelp: services share a port only when each sets `implicit-tls` and has a name of its own";
        }) ports
        ++ map (domain: {
          assertion = false;
          message = "listener name `${domain}` is the domain of app `${gateway.routes.${domain}.app}`\nhelp: a name is an app's or a listener's, since the gateway routes it by name";
        }) domains;
    })
  ];
}
