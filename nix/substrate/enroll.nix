# One system, rendered two ways. It carries no identity, no secrets and no
# cluster facts: what a host is arrives on its medium.
#
#   image  a raw disk image, written to the disk the machine keeps; the medium
#          rides an attached volume.
#   kexec  kernel + initrd + cmdline, loaded into RAM; the medium rides the
#          kernel cmdline as base64.
{ inputs, withSystem }:
let
  # `for` is the system the artifact boots on, `on` the system building it.
  # When they differ the member daemon is cross-compiled; everything else
  # substitutes or assembles under emulation.
  installer =
    {
      for,
      on ? for,
      carrier,
      authorizedKeys ? [ ],
      modules,
    }:
    let
      member =
        if on == for then
          withSystem for ({ config, ... }: config.packages.member)
        else
          withSystem on ({ config, ... }: config.packages."member-cross-${for}");
    in
    inputs.nixpkgs.lib.nixosSystem {
      system = for;
      modules = [
        # The disk recipe is a script rather than config: the system keeps its
        # own mounts, and 012-member substitutes the target device.
        inputs.disko.nixosModules.disko
        (import ../hardware/metal/disk.nix "/dev/012-enroll-target")
        (
          { pkgs, config, ... }:
          {
            disko.enableConfig = false;
            networking.hostName = "installer";
            # Reachable over the network by the operator's key alone.
            services.openssh = {
              enable = true;
              settings.PermitRootLogin = "prohibit-password";
            };
            users.users.root.openssh.authorizedKeys.keys = authorizedKeys;
            # Reads the medium its carrier delivers and enacts it. One
            # enrollment per boot.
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
                ExecStart = "${member}/bin/012-member --enroll ${carrier}";
                StandardOutput = "journal+console";
                StandardError = "journal+console";
                Restart = "on-failure";
                RestartSec = 5;
              };
            };
          }
        )
      ]
      ++ modules;
    };
in
{
  # The disk rendering: a raw image holding the system, written to the disk the
  # machine will keep. Its root grows to fill that disk on first boot.
  image =
    {
      for,
      on ? for,
      authorizedKeys ? [ ],
    }:
    (installer {
      inherit for on authorizedKeys;
      carrier = "disk";
      modules = [
        (
          {
            config,
            lib,
            pkgs,
            ...
          }:
          {
            # The image carries its own boot chain.
            boot.loader.grub.enable = false;
            boot.loader.systemd-boot.enable = true;
            boot.loader.efi.canTouchEfiVariables = false;
            # The root partition takes the rest of the disk at first boot.
            boot.growPartition = true;
            fileSystems."/" = {
              device = "/dev/disk/by-label/nixos";
              fsType = "ext4";
              autoResize = true;
            };
            fileSystems."/boot" = {
              device = "/dev/disk/by-label/ESP";
              fsType = "vfat";
            };
            system.build.image = import "${inputs.nixpkgs}/nixos/lib/make-disk-image.nix" {
              inherit config lib pkgs;
              name = "012-image-${for}";
              # Raw: written to a disk unchanged, and accepted wherever a
              # disk image is uploaded or attached.
              format = "raw";
              partitionTableType = "efi";
              label = "nixos";
              diskSize = "auto";
              additionalSpace = "512M";
              copyChannel = false;
              installBootLoader = true;
              touchEFIVars = false;
            };
          }
        )
      ];
    }).config.system.build.image;

  # The RAM rendering: kernel + initrd, the store riding the initrd as a
  # squashfs, and the boot params as a `cmdline` file. The medium is appended
  # to those params as `enroll.medium=<base64>`.
  kexec =
    {
      for,
      on ? for,
      authorizedKeys ? [ ],
    }:
    (installer {
      inherit for on authorizedKeys;
      carrier = "cmdline";
      modules = [
        "${inputs.nixpkgs}/nixos/modules/installer/netboot/netboot-minimal.nix"
        (
          { pkgs, config, ... }:
          {
            system.build.enrollKexec = pkgs.runCommand "enroll-kexec-${for}" { } ''
              mkdir $out
              ln -s ${config.system.build.kernel}/${config.system.boot.loader.kernelFile} $out/kernel
              ln -s ${config.system.build.netbootRamdisk}/initrd $out/initrd
              printf '%s' "init=${config.system.build.toplevel}/init ${toString config.boot.kernelParams}" \
                > $out/cmdline
            '';
          }
        )
      ];
    }).config.system.build.enrollKexec;
}
