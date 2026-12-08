# The base image of each Linux platform, `packages.<system>.image`: NixOS with the kernel and no
# component, on this flake's nixpkgs with its release as state version, as the raw GPT disk
# systemd-repart writes in the build sandbox, compressed by zstd into `base-<system>.raw.zst`.
# It boots, takes its credential from /boot/locket, and runs `locket kernel`, which waits for its
# declaration. The operator stamps a copy with a host's credential on its ESP.
#
# The ESP holds systemd-boot at the fallback path, one entry booting the system, and its kernel and
# initrd. The pool holds the system's closure, nix's database of it, and the system profile with
# the system as its first generation, so the first boot is an ordinary boot. The first switch
# writes systemd-boot-builder.py's own entries, and its garbage collection removes the image's
# entry, kernel and initrd: it removes each file of /EFI/nixos and each entry matching
# `nixos-.+\.conf` that no generation's entry names.
{ self, inputs, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      image =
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

          # The entry that boots the system, with the prefix systemd-boot-builder.py names its own
          # with.
          entry = pkgs.writeText "nixos-generation-1.conf" ''
            title ${config.system.nixos.distroName}
            sort-key ${config.boot.loader.systemd-boot.sortKey}
            version Generation 1
            linux /EFI/nixos/kernel.efi
            initrd /EFI/nixos/initrd.efi
            options init=${toplevel}/init ${toString config.boot.kernelParams}
          '';

          # /nix/var/nix of the pool: the database of the system's closure, with each registration
          # time fixed so equal systems build equal images, and the system profile's first
          # generation. As nixpkgs' dockerTools builds a layer's database.
          state =
            pkgs.runCommand "nix-state"
              {
                nativeBuildInputs = [
                  pkgs.buildPackages.nix
                  pkgs.buildPackages.sqlite
                ];
              }
              ''
                export NIX_REMOTE=local?root=$PWD USER=nobody
                nix-store --load-db < ${pkgs.closureInfo { rootPaths = [ toplevel ]; }}/registration
                sqlite3 nix/var/nix/db/db.sqlite "UPDATE ValidPaths SET registrationTime = $SOURCE_DATE_EPOCH"
                mkdir -p $out/profiles
                mv nix/var/nix/db $out/db
                ln -s ${toplevel} $out/profiles/system-1-link
                ln -s system-1-link $out/profiles/system
              '';
        in
        {
          imports = [ "${modulesPath}/image/repart.nix" ];

          nixpkgs.hostPlatform = system;
          system.stateVersion = lib.trivial.release;

          # systemd-repart's CopyFiles= follows a source that is a symlink, so a store path that is
          # a symlink would land as a copy of its target and fail its registered NAR hash. Each
          # such path's CopyFiles= becomes a MakeSymlinks= of the same link.
          system.build.image = lib.mkForce (
            config.image.repart.image.overrideAttrs (previous: {
              postPatch = (previous.postPatch or "") + ''
                chmod -R u+w $amendedRepartDefinitionsDir
                for definition in $amendedRepartDefinitionsDir/*.conf; do
                  while IFS= read -r line; do
                    source=''${line#CopyFiles=}
                    source=''${source%%:*}
                    if [[ $line == CopyFiles=/nix/store/* && -L $source ]]; then
                      echo "MakeSymlinks=$source:$(readlink "$source")"
                    else
                      echo "$line"
                    fi
                  done < "$definition" > "$definition.new"
                  mv "$definition.new" "$definition"
                done
              '';
            })
          );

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
                  "/EFI/nixos/kernel.efi".source = kernel;
                  "/EFI/nixos/initrd.efi".source = initrd;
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
                  "/nix/var/nix".source = state;
                  # The machine id's file, empty until systemd writes the id on first boot.
                  "/etc/machine-id".source = pkgs.emptyFile;
                };
                repartConfig = config.systemd.repart.partitions."20-pool" // {
                  Minimize = "guess";
                };
              };
            };
          };
        };

      base = inputs.nixpkgs.lib.nixosSystem {
        modules = [
          self.nixosModules.default
          image
        ];
      };
    in
    {
      packages = lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
        image =
          pkgs.runCommand "locket-base-${system}"
            {
              nativeBuildInputs = [ pkgs.zstd ];
              passthru = { inherit base; };
            }
            ''
              mkdir $out
              zstd -q -19 -T$NIX_BUILD_CORES ${base.config.system.build.image}/disk.raw \
                -o $out/base-${system}.raw.zst
            '';
      };
    };
}
