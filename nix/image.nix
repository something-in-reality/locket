# The system with which a host starts. `system.build.image` is a disk with the partitions of `disk.nix`, which is the same for
# every host of a platform.
{ self, pkgs }:
let
  platform = pkgs.stdenv.hostPlatform.system;
in
self.inputs.nixpkgs.lib.nixosSystem {
  modules = [
    (import ./host.nix {
      package = self.packages.${platform}.default;
      public = false;
    })
    ./disk.nix
    ./google-cloud.nix
    (
      {
        config,
        lib,
        modulesPath,
        pkgs,
        ...
      }:
      let
        inherit (config.system.build) toplevel;
        inherit (pkgs.stdenv.hostPlatform) efiArch;
      in
      {
        imports = [
          "${modulesPath}/image/repart.nix"
          "${modulesPath}/profiles/minimal.nix"
        ];

        nixpkgs.hostPlatform = platform;
        system.stateVersion = config.system.nixos.release;
        # Its leases are in `/var/lib/systemd`, which every host keeps.
        networking.useNetworkd = true;
        # The drivers without the firmware, which has more than the rest of the image.
        hardware.enableAllHardware = true;
        hardware.enableRedistributableFirmware = lib.mkForce false;
        nixpkgs.flake.source = lib.mkForce null;
        system.disableInstallerTools = true;
        system.build.installBootLoader = lib.mkForce "${pkgs.coreutils}/bin/true";
        # It has no other system to return to, and waits for its credential.
        boot.loader.systemd-boot = {
          enable = true;
          bootCounting.enable = lib.mkForce false;
        };
        # The host restores its state in its own system, which it boots.
        systemd.generators.locket-restore = lib.mkForce "/dev/null";
        system.switch.inhibitors.image = "locket";

        # The first start registers the paths of the store.
        boot.postBootCommands = ''
          if [ -e /nix/registration ]; then
            ${config.nix.package}/bin/nix-store --load-db < /nix/registration
            ${config.nix.package}/bin/nix-env --profile /nix/var/nix/profiles/system --set /run/booted-system
            rm /nix/registration
          fi
        '';

        # The definitions of its partitions, from which `systemd-repart` makes the disk of a guest.
        system.build.definitions = config.system.build.image.overrideAttrs {
          name = "definitions";
          dontBuild = true;
          installPhase = "cp -rL $finalRepartDefinitions $out";
          unsafeDiscardReferences = { };
        };

        image.repart = {
          enable = true;
          name = "locket";
          compression.enable = true;
          sectorSize = 512;
          partitions.esp = {
            contents = {
              "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
                "${config.systemd.package}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
              "/EFI/nixos/kernel.efi".source =
                "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
              "/EFI/nixos/initrd.efi".source =
                "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";
              "/loader/entries/nixos-image.conf".source = pkgs.writeText "entry" ''
                title image
                sort-key nixos
                version 0
                linux /EFI/nixos/kernel.efi
                initrd /EFI/nixos/initrd.efi
                options init=${toplevel}/init ${toString config.boot.kernelParams}
              '';
            };
            repartConfig = {
              Type = "esp";
              Format = "vfat";
              Label = "esp";
              SizeMinBytes = "1G";
            };
          };
          partitions.persist = {
            storePaths = [ toplevel ];
            contents = {
              "/etc/machine-id".source = pkgs.emptyFile;
              "/nix/registration".source = "${
                pkgs.closureInfo { rootPaths = config.image.repart.partitions.persist.storePaths; }
              }/registration";
              "/var/lib/locket/new".source = pkgs.emptyFile;
            };
            repartConfig = config.systemd.repart.partitions.persist // {
              Format = "ext4";
              Minimize = "guess";
            };
          };
        };
      }
    )
  ];
}
