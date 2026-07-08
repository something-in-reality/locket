# The member image: the enroll ISO's cloud sibling, a generic DigitalOcean
# image. No identity, no secrets, no cluster facts — everything a host *is*
# arrives at enrollment via the medium riding the droplet's user_data.
{ inputs, withSystem }:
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
    "${inputs.nixpkgs}/nixos/modules/virtualisation/digital-ocean-image.nix"
    (
      { pkgs, ... }:
      {
        system.stateVersion = inputs.nixpkgs.lib.trivial.release;
        networking.hostName = "member";
        # user_data is the enroll medium; only the enroll unit reads it.
        virtualisation.digitalOcean.rebuildFromUserData = false;
        # The image waits to be told what it is: it reads the medium from
        # the droplet's user_data — cached by the image's own metadata
        # unit — dials the palm that minted it, and proves the token.
        systemd.services."012-enroll" = {
          description = "012 enrollment";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          requires = [ "digitalocean-metadata.service" ];
          after = [
            "network-online.target"
            "digitalocean-metadata.service"
          ];
          path = [
            pkgs.nix
            pkgs.systemd
          ];
          serviceConfig = {
            ExecStart = "${palm-daemon}/bin/012-palm-daemon --enroll metadata";
            StandardOutput = "journal+console";
            StandardError = "journal+console";
            Restart = "on-failure";
            RestartSec = 5;
          };
        };
      }
    )
  ];
}).config.system.build.digitalOceanImage
