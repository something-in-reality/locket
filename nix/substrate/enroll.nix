# The enroll installer: the generic RAM-resident system that partitions,
# imports closure #1, writes identity, reboots. No identity, no secrets, no
# cluster facts — everything a host *is* arrives at enrollment via the medium.
# One installer, two deliveries: `image` wraps it as an ISO (the medium rides
# an attached disk), `kexec` as a netboot bundle (the medium rides the kernel
# cmdline).
{ inputs, withSystem }:
let
  # The system the installer boots on, and the system that builds it. When
  # they differ, the member daemon cross-compiles natively — rustc does not
  # survive emulation; everything else substitutes or assembles under it.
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
        # The disk recipe rides as a script, never as config: the installer
        # keeps its own mounts, and 012-member substitutes the real target
        # device at enrollment.
        inputs.disko.nixosModules.disko
        (import ../hardware/metal/disk.nix "/dev/012-enroll-target")
        (
          { pkgs, config, ... }:
          {
            disko.enableConfig = false;
            networking.hostName = "installer";
            # A stuck installer must be reachable over the network — enroll
            # runs as root in a throwaway RAM system, so the operator's key
            # on root is the one door; never a password.
            services.openssh = {
              enable = true;
              settings.PermitRootLogin = "prohibit-password";
            };
            users.users.root.openssh.authorizedKeys.keys = authorizedKeys;
            # The installer waits to be told what it is: it reads the medium
            # its carrier delivers, dials the palm that minted it, and proves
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
  # The attached-media delivery: one bootable ISO, the medium on a labeled disk.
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
        "${inputs.nixpkgs}/nixos/modules/installer/cd-dvd/installation-cd-minimal.nix"
        { isoImage.isoName = inputs.nixpkgs.lib.mkForce "enroll-${for}.iso"; }
      ];
    }).config.system.build.isoImage;

  # The kexec delivery: kernel + initrd (the squashfs store rides the initrd,
  # nixpkgs' netboot machinery) + the boot params as a `cmdline` file — palm
  # appends `enroll.medium=<base64>` and kexecs a running Linux into it.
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
