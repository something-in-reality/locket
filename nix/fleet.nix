# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations, with packagesFor supplying palm's native binaries at
# each host's architecture. `enrollImage`: { for, on } → the generic installer
# ISO — one per architecture, nothing else: no identity, no secrets, no
# cluster facts; everything a host *is* arrives at enrollment via the medium.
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
          irohd
          palmd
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

    enrollImage =
      {
        # The system the image boots on, and the system that builds it. When
        # they differ, palmd cross-compiles natively — rustc does not survive
        # emulation; everything else substitutes or assembles under it.
        for,
        on ? for,
      }:
      let
        palmd =
          if on == for then
            withSystem for ({ config, ... }: config.packages.palmd)
          else
            withSystem on ({ config, ... }: config.packages."palmd-cross-${for}");
      in
      (inputs.nixpkgs.lib.nixosSystem {
        system = for;
        modules = [
          "${inputs.nixpkgs}/nixos/modules/installer/cd-dvd/installation-cd-minimal.nix"
          # The disk recipe rides as a script, never as config: the ISO keeps
          # its own mounts, and palmd substitutes the real target device at
          # enrollment.
          inputs.disko.nixosModules.disko
          (import ./hardware/disk.nix "/dev/012-enroll-target")
          (
            { pkgs, config, ... }:
            {
              disko.enableConfig = false;
              isoImage.isoName = inputs.nixpkgs.lib.mkForce "enroll-${for}.iso";
              networking.hostName = "newborn";
              # The newborn waits to be told what it is: it reads the medium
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
                  ExecStart = "${palmd}/bin/palmd --enroll";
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
