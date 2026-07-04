# belmont's lib: the contracts a data repo re-exports. `composeLock`: lock →
# nixosConfigurations, with packagesFor supplying palm's native binaries at
# each host's architecture. `enrollImage`: lock → { for, on } → the generic
# installer ISO — no identity, no secrets, no host name; everything a host
# *is* arrives at enrollment.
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
        inherit lock packagesFor;
      }).nixosConfigurations;

    enrollImage =
      lock:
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
          (
            { pkgs, lib, ... }:
            {
              isoImage.isoName = "enroll-${lock.cluster}-${for}.iso";
              networking.hostName = "newborn";
              # The newborn waits to be told what it is: an ephemeral
              # endpoint, its id on the console, one enrollment per boot.
              systemd.services.enroll = {
                description = "012 enrollment";
                wantedBy = [ "multi-user.target" ];
                wants = [ "network-online.target" ];
                after = [ "network-online.target" ];
                path = [
                  pkgs.nix
                  pkgs.gptfdisk
                  pkgs.dosfstools
                  pkgs.e2fsprogs
                  pkgs.util-linux
                  pkgs.nixos-install-tools
                  pkgs.systemd
                ];
                serviceConfig = {
                  ExecStart =
                    "${palmd}/bin/palmd --enroll --cluster ${lock.cluster}"
                    + lib.optionalString (lock.relay_url or null != null) " --relay ${lock.relay_url}";
                  # The operator reads the endpoint id off the console.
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
