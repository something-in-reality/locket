# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations, with packagesFor supplying palm's native binaries at
# each host's architecture. Beside it, the substrate images — machines that
# are not members: `enrollImage`: { for, on } → the generic installer ISO (no
# identity, no secrets, no cluster facts; everything a host *is* arrives at
# enrollment via the medium), and `relayImage`: { domain, for } → the mesh's
# pre-mesh rendezvous, born and reborn by machine replacement.
{
  inputs,
  withSystem,
  ...
}:
let
  packagesFor =
    system:
    withSystem system (
      { config, ... }:
      {
        inherit (config.packages)
          palm
          network
          palm-daemon
          iroh-relay
          iggy-server
          ;
      }
    );
in
{
  flake.lib = {
    composeLock =
      lock:
      (import ./compose.nix {
        lib = inputs.nixpkgs.lib;
        nixpkgs = inputs.nixpkgs;
        inherit (inputs) disko impermanence;
        inherit lock packagesFor;
      }).nixosConfigurations;

    relayImage =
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
              systemd.services.iroh-relay = {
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
      }).config.system.build.digitalOceanImage;

    enrollImage =
      {
        # The system the image boots on, and the system that builds it. When
        # they differ, palm-daemon cross-compiles natively — rustc does not
        # survive emulation; everything else substitutes or assembles under it.
        for,
        on ? for,
      }:
      let
        palm-daemon =
          if on == for then
            withSystem for ({ config, ... }: config.packages.palm-daemon)
          else
            withSystem on ({ config, ... }: config.packages."palm-daemon-cross-${for}");
      in
      (inputs.nixpkgs.lib.nixosSystem {
        system = for;
        modules = [
          "${inputs.nixpkgs}/nixos/modules/installer/cd-dvd/installation-cd-minimal.nix"
          # The disk recipe rides as a script, never as config: the ISO keeps
          # its own mounts, and palm-daemon substitutes the real target device at
          # enrollment.
          inputs.disko.nixosModules.disko
          (import ./hardware/disk.nix "/dev/012-enroll-target")
          (
            { pkgs, config, ... }:
            {
              disko.enableConfig = false;
              isoImage.isoName = inputs.nixpkgs.lib.mkForce "enroll-${for}.iso";
              networking.hostName = "installer";
              # The installer waits to be told what it is: it reads the medium
              # the operator wrote, dials the palm that minted it, and proves
              # the token. One enrollment per boot.
              systemd.services.enroll = {
                description = "012 enrollment";
                wantedBy = [ "multi-user.target" ];
                wants = [ "network-online.target" ];
                after = [ "network-online.target" ];
                path = [
                  pkgs.nix
                  pkgs.util-linux
                  pkgs.e2fsprogs
                  pkgs.nixos-install-tools
                  pkgs.systemd
                ];
                environment.DISKO_SCRIPT = config.system.build.diskoScript;
                serviceConfig = {
                  ExecStart = "${palm-daemon}/bin/012-palm-daemon --enroll";
                  StandardOutput = "journal+console";
                  StandardError = "journal+console";
                  Restart = "on-failure";
                  RestartSec = 5;
                };
              };
            }
          )
        ];
      }).config.system.build.isoImage;
  };
}
