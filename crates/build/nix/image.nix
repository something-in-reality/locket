# A system's disk image, `system.build.image`: the raw GPT disk systemd-repart writes in the build
# sandbox, which `build::Image` copies and stamps with a host's credential.
#
# The ESP holds systemd-boot at the fallback path, and the system as NixOS's systemd-boot installs a
# generation: its entry, kernel and initrd, under the names systemd-boot-builder.py gives them. The
# pool holds the system's closure and its registration. On first boot nix's database loads the
# registration, and the system becomes the first generation of the system profile, the generation
# the ESP's entry names.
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

  # A store file at the path systemd-boot-builder.py copies it to.
  copy = file: {
    name = builtins.unsafeDiscardStringContext "/EFI/nixos/${baseNameOf (dirOf file)}-${baseNameOf file}.efi";
    value.source = file;
  };
  kernel = copy "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
  initrd = copy "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";

  # The first generation's entry, as systemd-boot-builder.py writes it.
  entry = pkgs.writeText "nixos-generation-1.conf" ''
    title ${config.system.nixos.distroName}
    sort-key ${config.boot.loader.systemd-boot.sortKey}
    version Generation 1
    linux ${kernel.name}
    initrd ${initrd.name}
    options init=${toplevel}/init ${toString config.boot.kernelParams}
  '';

  # The closure's store paths with their hashes and references, as `nix-store --load-db` reads them.
  registration = "${pkgs.closureInfo { rootPaths = [ toplevel ]; }}/registration";
in
{
  imports = [ "${modulesPath}/image/repart.nix" ];

  image.repart = {
    name = "disk";
    # The sector size firmware boots from, and `build::Image` reads the partition table in.
    sectorSize = 512;
    partitions = {
      "10-esp" = {
        contents = {
          "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
            "${config.systemd.package}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
          "/loader/entries/nixos-generation-1.conf".source = entry;
        }
        // lib.listToAttrs [
          kernel
          initrd
        ];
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

  # On first boot, before systemd starts.
  boot.postBootCommands = ''
    if [ -f /pool/nix-path-registration ]; then
      ${config.nix.package.out}/bin/nix-store --load-db < /pool/nix-path-registration \
        && ${config.nix.package.out}/bin/nix-env --profile /nix/var/nix/profiles/system --set /run/current-system \
        && rm /pool/nix-path-registration
    fi
  '';
}
