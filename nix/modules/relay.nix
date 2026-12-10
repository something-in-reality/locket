# The locket's relay: iroh's `iroh-relay`, run on a NixOS edge of a locket that states `relay`,
# at that name.
#
# The edge's `reverse-proxy` passes each connection whose ClientHello names the relay, bytes
# untouched, to the relay's HTTPS on a loopback address; it orders the relay's certificate and
# writes its chain and key into its own state directory, the kernel's `reverse-proxy/`, which the
# relay reloads; and it answers the relay's admission on a loopback port, admitting the locket's
# endpoint and each host's of the newest declaration. The addresses are `reverse-proxy`'s
# settings, read from its `component.toml`. QUIC address discovery listens on a UDP port of every
# address, which the edge's vendor's firewall and its own admit (`locket.requirements.firewall`).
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
  settings = (lib.importTOML ../../components/reverse-proxy/component.toml).settings;
  # `reverse-proxy`'s state directory, under the kernel's (nixos.nix).
  state = "/var/lib/locket/reverse-proxy";
  name = config.locket.relay;
  # The UDP port of QUIC address discovery, on every address.
  quic = 7842;

  configuration = (pkgs.formats.toml { }).generate "iroh-relay.toml" {
    enable_relay = true;
    # The plain HTTP listener, which nothing reaches: `reverse-proxy` holds port 80.
    http_bind_addr = "127.0.0.1:7845";
    relay_urls = [ "https://${name}/" ];
    enable_quic_addr_discovery = true;
    enable_metrics = false;
    tls = {
      hostname = name;
      https_bind_addr = settings."relay-https";
      quic_bind_addr = "[::]:${toString quic}";
      cert_mode = "Reloading";
      # `reverse-proxy`'s `RELAY_CHAIN` and `RELAY_KEY`.
      manual_cert_path = "${state}/relay-chain.pem";
      manual_key_path = "${state}/relay-key.pem";
    };
    access.http.url = "http://127.0.0.1:${settings."relay-access"}/";
  };
in
{
  config = lib.mkIf (name != null && lib.elem "edge" config.locket.roles) {
    # The edge's vendor's firewall, and its own, admit QUIC address discovery.
    locket.requirements.firewall.udp = [ quic ];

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
        # Its certificate is written once `reverse-proxy` holds one; until then it does not start.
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
