# The enroll image: the generic installer ISO. No identity, no secrets, no
# cluster facts — everything a host *is* arrives at enrollment via the medium.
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
    "${inputs.nixpkgs}/nixos/modules/installer/cd-dvd/installation-cd-minimal.nix"
    # The disk recipe rides as a script, never as config: the ISO keeps
    # its own mounts, and palm-daemon substitutes the real target device at
    # enrollment.
    inputs.disko.nixosModules.disko
    (import ../hardware/metal/disk.nix "/dev/012-enroll-target")
    (
      { pkgs, config, ... }:
      {
        disko.enableConfig = false;
        isoImage.isoName = inputs.nixpkgs.lib.mkForce "enroll-${for}.iso";
        networking.hostName = "installer";
        # The installer waits to be told what it is: it reads the medium
        # the operator wrote, dials the palm that minted it, and proves
        # the token. One enrollment per boot.
        systemd.services."012-enroll" = {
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
            ExecStart = "${palm-daemon}/bin/012-palm-daemon --enroll disk";
            StandardOutput = "journal+console";
            StandardError = "journal+console";
            Restart = "on-failure";
            RestartSec = 5;
          };
        };
      }
    )
  ];
}).config.system.build.isoImage
