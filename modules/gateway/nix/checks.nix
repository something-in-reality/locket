# The check `gateway`, over declaration's fixture with its relay at `https://relay.example.org/`:
# `dev-3`, whose `locket.edge.enable` sets `locket.gateway.enable` and which runs the relay, is the
# edge; `dev-5`, with the TCP ingress `imap.example.com`, the forwarder. The edge routes the
# relay's name on 443 to the relay's loopback port without a PROXY header and every other host's
# TCP ingress to its forwarder behind one, requires the relay's name, and admits the relay's UDP
# port; the forwarder names the edge and delivers its own ingress. A relay off the edge, and one
# while `[locket] relay` is missing or not `https://<name>/`, is refused.
{
  self,
  inputs,
  lib,
  pkgs,
  ...
}:
let
  rendered =
    name: relay:
    lib.recursiveUpdate (lib.importTOML ../../../core/build/tests/configuration/${name}.toml) (
      lib.optionalAttrs (relay != null) { membership.locket.relay = relay; }
    );
  # The fixture's edge module's option, as this module's, and a program of no build, so reading
  # the gateway's configuration builds nothing of the workspace.
  edge =
    { config, ... }:
    {
      options.locket.edge.enable = lib.mkEnableOption "the edge";
      config.locket.gateway = {
        inherit (config.locket.edge) enable;
        package = pkgs.writeShellScriptBin "locket-gateway" "";
      };
    };
  relay = {
    locket.gateway.relay = {
      enable = true;
      contact = "admin@example.org";
    };
  };

  # The system of `configuration`, with this module and `stated` on its host.
  compose =
    stated: configuration:
    self.lib.compose {
      inherit configuration;
      infrastructure = ../../../core/declaration/tests/fixture;
      inputs = {
        inherit (inputs) nixpkgs nix-darwin;
        locket = self;
      };
      systems = fixture;
      modules = {
        nixos = [
          ./module.nix
          edge
        ]
        ++ stated.${configuration.name} or [ ];
        darwin = [ ];
      };
    };
  fixture = lib.genAttrs [ "dev-3" "dev-5" "laptop" "local-server" ] (
    name: compose { dev-3 = [ relay ]; } (rendered name "https://relay.example.org/")
  );

  # The messages of the failed assertions of `composed`.
  refused =
    composed:
    map (assertion: assertion.message) (
      lib.filter (assertion: !assertion.assertion) composed.config.assertions
    );
  # The last word of `service`'s ExecStart: its configuration file.
  file = service: lib.last (lib.splitString " " service.serviceConfig.ExecStart);

  host = fixture.dev-3.config;
  configuration = builtins.fromJSON (builtins.readFile (file host.systemd.services.locket-gateway));
  forwarder = builtins.fromJSON (
    builtins.readFile (file fixture.dev-5.config.systemd.services.locket-gateway)
  );
  server = lib.importTOML (file host.systemd.services.iroh-relay);
  forwarded = {
    name = "imap.example.com";
    port = 993;
    local = 1993;
    implicit-tls = true;
    proxy-protocol = true;
  };
in
{
  gateway =
    assert refused fixture.dev-3 == [ ] && refused fixture.dev-5 == [ ];
    assert !(configuration ? edge);
    assert
      configuration.tcp == [
        {
          name = "relay.example.org";
          port = 443;
          local = 3443;
          implicit-tls = true;
          proxy-protocol = false;
        }
        (
          forwarded
          // {
            forwarder = {
              host = "dev-5";
              unit = "gateway";
            };
          }
        )
      ];
    assert
      forwarder == {
        edge = {
          host = "dev-3";
          unit = "gateway";
        };
        http = { };
        tcp = [ forwarded ];
      };
    assert lib.elem "relay.example.org" host.locket.requires.names;
    assert lib.elem 7842 host.networking.firewall.allowedUDPPorts;
    assert
      server.tls.hostname == "relay.example.org"
      && server.tls.https_bind_addr == "127.0.0.1:3443"
      && server.enable_quic_addr_discovery;
    assert !(fixture.dev-5.config.systemd.services ? iroh-relay);
    assert
      refused (compose { dev-3 = [ relay ]; } (rendered "dev-3" null)) == [
        "relay URL missing in locket's `[locket] relay`\nhelp: state `relay = \"https://relay.<domain>\"` under `[locket]`"
      ];
    assert
      refused (compose { dev-3 = [ relay ]; } (rendered "dev-3" "https://relay.example.org:8443/")) == [
        "relay URL `https://relay.example.org:8443/` not of the form `https://<name>/` in locket's `[locket] relay`\nhelp: state `relay = \"https://relay.<domain>\"` under `[locket]`"
      ];
    assert
      refused (compose { dev-5 = [ relay ]; } (rendered "dev-5" "https://relay.example.org/")) == [
        "relay on host `dev-5`, which is not the gateway\nhelp: set `locket.gateway.relay.enable` on the host that sets `locket.gateway.enable`"
      ];
    pkgs.emptyFile;
}
