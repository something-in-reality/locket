# The disk of a machine whose store has its system and `paths`: `system.build.image`.
paths:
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
  storePaths = [ toplevel ] ++ paths;
in
{
  imports = [ "${modulesPath}/image/repart.nix" ];
  image.repart = {
    enable = true;
    name = "disk";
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
    partitions.root = {
      inherit storePaths;
      contents = {
        "/etc/machine-id".source = pkgs.emptyFile;
        "/nix/var/nix/profiles".source = pkgs.runCommand "profiles" { } ''
          mkdir $out
          ln -s ${toplevel} $out/system-1-link
          ln -s system-1-link $out/system
        '';
        # The paths of the store, for `nix-store --load-db`.
        "/registration".source = "${pkgs.closureInfo { rootPaths = storePaths; }}/registration";
      };
      repartConfig = {
        Type = "root";
        Format = "ext4";
        Label = "root";
        SizeMinBytes = "5G";
      };
    };
  };
}
