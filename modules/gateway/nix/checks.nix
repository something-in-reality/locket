# The check `gateway`, over declaration's fixture with its relay at `https://relay.example.org/`:
# `dev-3`, whose `locket.edge.enable` sets `locket.gateway.enable`, is the edge; `dev-5`, with the
# TCP ingress `imap.example.com`, the forwarder. The edge serves the relay at its name, requires
# that name and admits the relay's UDP port, and routes every other host's TCP ingress to its
# forwarder; the forwarder names the edge and delivers its own ingress. No host runs a relay
# service of its own, and the edge of a locket that states no relay serves none. A relay URL
# other than `https://<name>/` is refused on the edge.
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

  # The system of `configuration`, with this module.
  compose =
    configuration:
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
        ];
        darwin = [ ];
      };
    };
  fixture = lib.genAttrs [ "dev-3" "dev-5" "laptop" "local-server" ] (
    name: compose (rendered name "https://relay.example.org/")
  );

  # The messages of the failed assertions of `composed`.
  refused =
    composed:
    map (assertion: assertion.message) (
      lib.filter (assertion: !assertion.assertion) composed.config.assertions
    );
  # The last word of `service`'s ExecStart: its configuration file.
  file = service: lib.last (lib.splitString " " service.serviceConfig.ExecStart);

  # The configuration of the gateway of `composed`.
  read =
    composed:
    builtins.fromJSON (builtins.readFile (file composed.config.systemd.services.locket-gateway));
  host = fixture.dev-3.config;
  configuration = read fixture.dev-3;
  unrelayed = compose (rendered "dev-3" null);
  forwarder = read fixture.dev-5;
  forwarded = {
    name = "imap.example.com";
    port = 993;
    local = 1993;
    implicit-tls = true;
  };
in
{
  gateway =
    assert refused fixture.dev-3 == [ ] && refused fixture.dev-5 == [ ];
    assert !(configuration ? edge);
    assert
      configuration.tcp == [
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
    assert
      configuration.relay == {
        name = "relay.example.org";
        quic = 7842;
      };
    assert !(forwarder ? relay);
    assert lib.elem "relay.example.org" host.locket.requires.names;
    assert lib.elem 7842 host.networking.firewall.allowedUDPPorts;
    assert !(host.systemd.services ? iroh-relay);
    assert
      !(read unrelayed ? relay) && !lib.elem 7842 unrelayed.config.networking.firewall.allowedUDPPorts;
    assert refused unrelayed == [ ];
    assert
      refused (compose (rendered "dev-3" "https://relay.example.org:8443/")) == [
        "relay URL `https://relay.example.org:8443/` not of the form `https://<name>/` in `[locket] relay`\nhelp: state `relay = \"https://relay.<domain>/\"` under `[locket]`"
      ];
    pkgs.emptyFile;
}
