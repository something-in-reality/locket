# The locket's relay: iroh's `iroh-relay`, run at that name on the first edge that runs NixOS, by
# name, of a locket that configures `relay`, where lib.outputs sets `locket.relaying`.
#
# It is host software served like any other through `locket.serve`: the edges pass each
# connection whose ClientHello names the relay, bytes untouched, to the relay's HTTPS on a loopback
# address, without a PROXY header, which iroh-relay does not read. `edge` writes the relay's
# certificate and key at `locket.serve.<relay>.certificate`, which the relay reloads. The relay
# asks `edge` on the host's loopback whether a client may connect (`relay-access`, the edge's
# setting), which admits the locket's endpoint and each host's of the newest declaration. QUIC
# address discovery listens on a UDP port of every address, which the edge's firewall admits, and
# so its vendor's.
#
# The relay runs as root with no capability, so it reads the files the kernel writes, root's alone.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  # The edge's settings, from its `component.toml`.
  settings = (lib.importTOML ../../components/edge/component.toml).settings;
  name = config.locket.relay;
  # The relay's HTTPS, on the loopback address, which the edges forward the relay's name to.
  https = 7843;
  # The UDP port of QUIC address discovery, on every address.
  quic = 7842;
  certificate = config.locket.serve.${name}.certificate;
  # Whether the host runs the relay: the edge that serves the relay of a locket that configures
  # one, running the kernel.
  runs = config.services.locket.enable && name != null && config.locket.relaying;

  configuration = (pkgs.formats.toml { }).generate "iroh-relay.toml" {
    enable_relay = true;
    # The plain HTTP listener, which nothing reaches: the edge holds port 80.
    http_bind_addr = "127.0.0.1:7845";
    relay_urls = [ "https://${name}/" ];
    enable_quic_addr_discovery = true;
    enable_metrics = false;
    tls = {
      hostname = name;
      https_bind_addr = "127.0.0.1:${toString https}";
      quic_bind_addr = "[::]:${toString quic}";
      cert_mode = "Reloading";
      manual_cert_path = certificate.chain;
      manual_key_path = certificate.key;
    };
    access.http.url = "http://127.0.0.1:${settings."relay-access"}/";
  };
in
{
  options.locket.relaying = lib.mkOption {
    type = lib.types.bool;
    default = false;
    description = "Whether the host serves the locket's relay: lib.outputs sets it on the locket's first edge that runs NixOS, by name.";
  };

  config = lib.mkIf runs {
    locket.serve.${name}.tcp."443" = {
      port = https;
      tls = "passthrough";
      proxy = false;
    };

    networking.firewall.allowedUDPPorts = [ quic ];

    systemd.services.iroh-relay = {
      description = "the locket's relay";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${
          lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.iroh-relay
        } --config-path ${configuration}";
        # Its certificate is written once the orderer has one; until then it does not start.
        Restart = "always";
        RestartSec = "10s";
        CapabilityBoundingSet = "";
        AmbientCapabilities = "";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
        ];
      };
    };
  };
}
