# A system's disk image, `system.build.image`: the raw GPT disk systemd-repart writes in the build
# sandbox, which `build::Image::stamp` copies with a host's credential.
#
# The ESP holds systemd-boot at the fallback path, one entry booting the system as generation 1,
# and the kernel and initrd under the names systemd-boot-builder.py gives them. The pool holds the
# system's closure and its registration. On first boot nix's database loads the registration, and
# the system becomes the first generation of the system profile. The first switch rewrites the ESP
# with systemd-boot-builder.py's own entries.
{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:
let
  toplevel = config.system.build.toplevel;
  efiArch = pkgs.stdenv.hostPlatform.efiArch;

  kernel = "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
  initrd = "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";

  # The ESP's path systemd-boot-builder.py copies a store file to.
  efi =
    file:
    builtins.unsafeDiscardStringContext "/EFI/nixos/${baseNameOf (dirOf file)}-${baseNameOf file}.efi";

  # The entry that boots the system as generation 1.
  entry = pkgs.writeText "nixos-generation-1.conf" ''
    title ${config.system.nixos.distroName}
    sort-key ${config.boot.loader.systemd-boot.sortKey}
    version Generation 1
    linux ${efi kernel}
    initrd ${efi initrd}
    options init=${toplevel}/init ${toString config.boot.kernelParams}
  '';

  # The closure's store paths with their hashes and references, as `nix-store --load-db` reads them.
  registration = "${pkgs.closureInfo { rootPaths = [ toplevel ]; }}/registration";
in
{
  imports = [ "${modulesPath}/image/repart.nix" ];

  image.repart = {
    enable = true;
    name = "disk";
    # The targets' logical sector size.
    sectorSize = 512;
    partitions = {
      "10-esp" = {
        contents = {
          "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
            "${config.systemd.package}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
          "/loader/entries/nixos-generation-1.conf".source = entry;
          ${efi kernel}.source = kernel;
          ${efi initrd}.source = initrd;
        };
        repartConfig = {
          Type = "esp";
          Format = "vfat";
          Label = "esp";
          SizeMinBytes = "1G";
          SizeMaxBytes = "1G";
        };
      };
      "20-pool" = {
        storePaths = [ toplevel ];
        contents = {
          "/nix-path-registration".source = registration;
          # The machine id's file, empty until systemd writes the id on first boot.
          "/etc/machine-id".source = pkgs.emptyFile;
        };
        repartConfig = config.systemd.repart.partitions."20-pool" // {
          Minimize = "guess";
        };
      };
    };
  };

  # On first boot, before systemd starts: the registration loads into nix's database, the system
  # becomes the system profile's first generation, and the registration is removed. Each step
  # runs only once the one before it succeeds.
  boot.postBootCommands = ''
    if [ -f /pool/nix-path-registration ]; then
      (
        set -euo pipefail
        ${config.nix.package.out}/bin/nix-store --load-db < /pool/nix-path-registration
        ${config.nix.package.out}/bin/nix-env --profile /nix/var/nix/profiles/system --set /run/current-system
        rm /pool/nix-path-registration
      )
    fi
  '';
}
