# The relay image: the mesh's pre-mesh rendezvous, a DigitalOcean image. The
# digital-ocean specificity — the image module, the QUIC/ACME ports — lives
# here, named and contained.
{ inputs, withSystem }:
{
  # The relay's public domain — its A record and ACME hostname.
  domain,
  # The ACME contact email — iroh-relay's LetsEncrypt integration
  # refuses to run without one.
  contact ? "admin@${domain}",
  # The system it boots on; foreign Rust rides a remote builder.
  for,
}:
let
  iroh-relay = withSystem for ({ config, ... }: config.packages.iroh-relay);
in
(inputs.nixpkgs.lib.nixosSystem {
  system = for;
  modules = [
    "${inputs.nixpkgs}/nixos/modules/virtualisation/digital-ocean-image.nix"
    (
      { pkgs, ... }:
      let
        relayToml = (pkgs.formats.toml { }).generate "iroh-relay.toml" {
          http_bind_addr = "[::]:80";
          enable_quic_addr_discovery = true;
          tls = {
            https_bind_addr = "[::]:443";
            cert_mode = "LetsEncrypt";
            hostname = domain;
            inherit contact;
            cert_dir = "/var/lib/iroh-relay";
          };
        };
      in
      {
        system.stateVersion = inputs.nixpkgs.lib.trivial.release;
        networking.hostName = "relay";
        networking.firewall.allowedTCPPorts = [
          80 # ACME HTTP-01
          443
        ];
        networking.firewall.allowedUDPPorts = [ 7842 ]; # QUIC address discovery
        # Open, deliberately: an enrolling installer dials with an
        # ephemeral endpoint id no allowlist can hold, and the relay
        # carries only ciphertext. Membership gating returns when
        # enrollment mints installers a derived identity.
        systemd.services."012-relay" = {
          description = "iroh relay";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ];
          serviceConfig = {
            ExecStart = "${iroh-relay}/bin/iroh-relay --config-path ${relayToml}";
            DynamicUser = true;
            StateDirectory = "iroh-relay"; # ACME certs survive restarts
            AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
            CapabilityBoundingSet = [ "CAP_NET_BIND_SERVICE" ];
            Restart = "on-failure";
            RestartSec = 5;
          };
        };
      }
    )
  ];
}).config.system.build.digitalOceanImage
