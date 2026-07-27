# The birth artifact: one NixOS system delivered as a UKI inside a GPT disk
# image. The image is the machine — the same ESP, the same pool, the same
# tmpfs root and persist set that the closure it converges into believes in
# (hardware/metal), so an identity written at birth is still there after the
# first reboot. The disk itself does not ship: the UKI carries the enroll
# system's whole store in its initrd, and systemd-repart in the initrd writes
# the partitions onto whatever disk the machine turns out to have. Beside the
# raw image sits offsets.json: where the UKI and its cmdline region lie in
# those bytes, so palm can stamp one host's medium into the cmdline without
# parsing FAT or PE, and without moving a byte.
{ inputs, withSystem }:
let
  # The cmdline region is a fixed width, so a rewrite moves no byte of the
  # image, and carries a sentinel to assert against before the padding is
  # touched. The kernel's COMMAND_LINE_SIZE is 2048 on both architectures;
  # the rest of the distance is headroom.
  region = 1792;
  sentinel = "012.pad=cmdline-region-6c1f9e2b";
  layout = import ../hardware/metal/layout.nix;
in
# `for` is the system the image boots on, `on` the system building it. When
# they differ the member daemon is cross-compiled; everything else builds for
# `for`, because the kernel, the initrd and the closure are all its bytes.
# `closure` is one host's toplevel, shipped in the pool so a genesis machine
# converges with no log to read it from.
{
  for,
  on ? for,
  closure ? null,
}:
let
  member =
    if on == for then
      withSystem for ({ config, ... }: config.packages.member)
    else
      withSystem on ({ config, ... }: config.packages."member-cross-${for}");

  nixos = inputs.nixpkgs.lib.nixosSystem {
    system = for;
    modules = [
      (
        {
          config,
          lib,
          pkgs,
          modulesPath,
          utils,
          ...
        }:
        let
          head = "init=${config.system.build.toplevel}/init ${toString config.boot.kernelParams} ${sentinel}";
          # ukify collapses a cmdline given as a string and would eat the
          # padding; the @path form is copied verbatim. The build fails here
          # rather than at boot when the region outgrows what the kernel reads.
          cmdline =
            pkgs.runCommand "012-cmdline"
              {
                inherit (config.boot.kernelPackages.kernel) configfile;
                text = head + lib.strings.replicate (region - lib.stringLength head) " ";
                passAsFile = [ "text" ];
              }
              ''
                limit=$(sed -n 's/^CONFIG_COMMAND_LINE_SIZE=\([0-9]*\)$/\1/p' $configfile)
                # Absent on x86_64 and aarch64, where the size is a header constant.
                limit=''${limit:-2048}
                width=$(stat --format=%s $textPath)
                if [ "$width" -ge "$limit" ]; then
                  echo "the cmdline region is $width bytes; the kernel reads $limit" >&2
                  exit 1
                fi
                cp $textPath $out
              '';

          # The enroll system's own store, carried by the thing that boots it.
          # It rides beside the initrd rather than inside it: a store holding
          # the initrd cannot also be held by it.
          store = pkgs.callPackage "${modulesPath}/../lib/make-squashfs.nix" {
            fileName = "012-store";
            storeContents = [ config.system.build.toplevel ];
            comp = "zstd -Xcompression-level 19";
          };
          ramdisk = pkgs.makeInitrdNG {
            inherit (config.boot.initrd) compressor compressorArgs;
            prepend = [ "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}" ];
            contents = [
              {
                source = store;
                target = "/012-store.squashfs";
              }
            ];
          };

          # repart's own sections in repart's own format: the disk this image
          # writes and the disk a composed host mounts are one declaration,
          # read here and in hardware/metal/pool.nix.
          definitions = utils.systemdUtils.lib.definitions "repart.d" (pkgs.formats.ini {
            listsAsDuplicateKeys = true;
          }) (lib.mapAttrs (_: part: { Partition = part; }) layout.partitions);

          assemble = pkgs.writeShellApplication {
            name = "012-assemble-disk";
            runtimeInputs = [
              pkgs.coreutils
              config.boot.initrd.systemd.package
            ];
            text = ''
              loader=/sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f

              refuse() {
                echo "012: $*"
                echo "012: no disk is named, so none is written."
                systemctl --force --force halt
                exit 1
              }

              # The partition nodes and the by-partuuid links are udev's work.
              udevadm settle

              # The disk a partition belongs to, by the device tree:
              # /sys/class/block/<part> is a symlink whose parent directory is
              # the whole device.
              parent() {
                local sys
                sys=$(readlink -f "/sys/class/block/''${1##*/}")
                [ -e "$sys/partition" ] || return 1
                sys=''${sys%/*}
                echo "/dev/''${sys##*/}"
              }

              disk=""
              if [ -r "$loader" ]; then
                # systemd-stub publishes the partition the firmware loaded the
                # UKI from, which is where the ESP is — not a guess. efivarfs
                # prefixes four attribute bytes, and the value is UTF-16LE:
                # for an ASCII UUID, the same bytes with the NULs taken out.
                # The firmware spells it in capitals and udev in lower case.
                uuid=$(tail -c +5 "$loader" | tr -d '\0' | tr '[:upper:]' '[:lower:]')
                part="/dev/disk/by-partuuid/$uuid"
                [ -b "$part" ] || refuse "booted from partition $uuid, which this machine does not have"
                disk=$(parent "$(readlink -f "$part")") || refuse "partition $uuid is a whole disk"
                echo "012: booted from $part; assembling $disk"
              else
                # Netbooted: nothing was loaded off a disk, and the only safe
                # reading of "the disk" is that there is exactly one.
                count=0
                for sys in /sys/block/*; do
                  # loop, ram, dm and md devices have no backing device.
                  [ -e "$sys/device" ] || continue
                  [ "$(cat "$sys/removable")" = "0" ] || continue
                  disk="/dev/''${sys##*/}"
                  count=$((count + 1))
                done
                [ "$count" -eq 1 ] || refuse "netbooted, and this machine has $count non-removable disks"
                echo "012: netbooted; the one disk is $disk"
              fi

              systemd-repart --definitions=/etc/repart.d --dry-run=no --empty=allow "$disk"
            '';
          };
        in
        {
          imports = [
            "${modulesPath}/image/repart.nix"
            (import ../hardware/metal/pool.nix { inherit (inputs) impermanence; })
          ];

          system.stateVersion = lib.trivial.release;
          # Until the first convergence, the machine has no name of its own —
          # its name is what the medium says it is.
          networking.hostName = "enroll";

          # Reads the medium stamped into the cmdline this booted with,
          # writes the identity it names, and converges.
          systemd.services."012-enroll" = {
            description = "012 birth";
            wantedBy = [ "multi-user.target" ];
            wants = [ "network-online.target" ];
            after = [ "network-online.target" ];
            path = [
              pkgs.nix
              pkgs.systemd
            ];
            serviceConfig = {
              ExecStart = "${member}/bin/012-member --enroll cmdline";
              StandardOutput = "journal+console";
              StandardError = "journal+console";
              Restart = "on-failure";
              RestartSec = 5;
            };
          };

          # Closure #1 arrives as blobs across the mesh, read through this
          # machine's own face — the same substituter every grown member has.
          nix.settings.extra-substituters = [ "http://127.0.0.1:8090" ];

          # Birth is unattended, so its console is the whole diagnostic. The
          # last `console=` becomes /dev/console, so the serial port comes
          # second — x86_64 would otherwise say everything to a VGA screen no
          # droplet, headless machine or USB-stick birth has.
          boot.kernelParams = [
            "console=tty0"
            "console=${if pkgs.stdenv.hostPlatform.isx86_64 then "ttyS0" else "ttyAMA0"}"
          ];

          # Nothing installs a boot loader: the UKI at the removable-media
          # path is what the firmware runs, and the first converge installs
          # the machine's own from there.
          boot.loader.grub.enable = false;
          boot.uki.settings.UKI.Cmdline = "@${cmdline}";
          boot.uki.settings.UKI.Initrd = lib.mkForce "${ramdisk}/${config.system.boot.loader.initrdFile}";

          # The medium is whatever the machine was handed: a USB stick, a
          # virtio disk on a hypervisor or a droplet, or the SATA/NVMe drive
          # the defaults already cover. x86_64 builds virtio as modules, so an
          # initrd without these never finds its own disk.
          boot.initrd.availableKernelModules = [
            "loop"
            "squashfs"
            "uas"
            "virtio_blk"
            "virtio_mmio"
            "virtio_net"
            "virtio_pci"
            "virtio_scsi"
          ];

          # /nix is the one mount the image does not take from the metal
          # module: a machine whose store is still in RAM cannot bind it out
          # of a disk it has not written yet. Everything written through the
          # overlay lands in the pool, at the path the closure this converges
          # into will look for it.
          boot.initrd.systemd.enable = true;
          fileSystems."/nix" = lib.mkForce {
            device = "tmpfs";
            fsType = "tmpfs";
            options = [ "mode=0755" ];
            neededForBoot = true;
          };
          # The path is the initramfs's own: stage 1 prefixes /sysroot onto
          # what it mounts only for bind mounts.
          fileSystems."/nix/.store" = {
            device = "/012-store.squashfs";
            fsType = "squashfs";
            options = [ "loop" ];
            neededForBoot = true;
          };
          fileSystems."/nix/store" = {
            overlay = {
              lowerdir = [ "/nix/.store" ];
              upperdir = "/pool/nix/store";
              workdir = "/pool/nix/.work";
            };
            neededForBoot = true;
          };
          # The database and the system profile the first converge writes are
          # the next boot's, so they belong on the disk and not in RAM.
          fileSystems."/nix/var" = {
            device = "/pool/nix/var";
            fsType = "none";
            options = [ "bind" ];
            neededForBoot = true;
          };

          # The disk is resolved at boot, not declared — a generic image
          # cannot name one — and stage 1 writes the partitions before
          # anything mounts them.
          boot.initrd.systemd.contents."/etc/repart.d".source = definitions;
          boot.initrd.systemd.storePaths = [ assemble ];
          # loop and overlay cannot be autoloaded on demand — the first thing
          # that would ask for them is the mount that needs them already up.
          boot.initrd.kernelModules = [
            "loop"
            "overlay"
          ];
          boot.initrd.systemd.services."012-assemble" = {
            description = "Assemble the machine's disk";
            wantedBy = [ "initrd-root-fs.target" ];
            before = [
              "initrd-root-fs.target"
              "shutdown.target"
              "initrd-switch-root.target"
            ];
            conflicts = [
              "shutdown.target"
              "initrd-switch-root.target"
            ];
            after = [ "systemd-udev-trigger.service" ];
            wants = [ "systemd-udev-trigger.service" ];
            unitConfig.DefaultDependencies = false;
            serviceConfig = {
              Type = "oneshot";
              RemainAfterExit = true;
              ExecStart = lib.getExe assemble;
              StandardOutput = "journal+console";
              StandardError = "journal+console";
            };
          };

          image.repart = {
            name = "012-image-${for}";
            # OVMF cannot read an image of 4096-byte sectors.
            sectorSize = 512;
            partitions = {
              "10-esp" = {
                contents."/EFI/BOOT/BOOT${lib.toUpper pkgs.stdenv.hostPlatform.efiArch}.EFI".source =
                  "${config.system.build.uki}/${config.system.boot.loader.ukiFile}";
                repartConfig = layout.esp;
              };
            }
            // lib.optionalAttrs (closure != null) {
              "20-pool" = {
                storePaths = [ closure ];
                repartConfig = layout.pool // {
                  # `best` needs a loop device to shrink ext4, which a Nix
                  # build does not have; repart grows the pool on first boot
                  # regardless.
                  Minimize = "guess";
                };
              };
            };
          };
        }
      )
    ];
  };

  inherit (nixos) config pkgs;
  uki = "${config.system.build.uki}/${config.system.boot.loader.ukiFile}";

  # Every offset is a byte offset into the raw image. FAT promises no
  # contiguity, so the UKI must be found whole and once: a fragmenting future
  # fails the build instead of shipping a manifest that lies.
  manifest = pkgs.writeText "offsets.py" ''
    import json
    import mmap
    import sys

    import pefile

    image, uki, esp = sys.argv[1], sys.argv[2], int(sys.argv[3])
    body = open(uki, "rb").read()
    head = body[: 1 << 16]

    with open(image, "rb") as f:
        span = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        hits = []
        at = span.find(head)
        while at != -1:
            hits.append(at)
            at = span.find(head, at + 1)
        if len(hits) != 1:
            sys.exit("the UKI head lies in the image %d times, not once" % len(hits))
        offset = hits[0]
        if span[offset : offset + len(body)] != body:
            sys.exit("the UKI is fragmented in the image at %d" % offset)

    pe = pefile.PE(uki, fast_load=True)
    cmdline = next(s for s in pe.sections if s.Name.rstrip(b"\0") == b".cmdline")

    json.dump(
        {
            "image": image.rsplit("/", 1)[-1],
            "esp_offset": esp,
            "uki_offset": offset,
            "cmdline_offset": offset + cmdline.PointerToRawData,
            "cmdline_size": cmdline.Misc_VirtualSize,
            "cmdline_header_offset": offset + cmdline.get_file_offset(),
        },
        sys.stdout,
        indent=2,
    )
  '';
in
pkgs.runCommand "012-image-${for}"
  {
    nativeBuildInputs = [
      pkgs.jq
      (pkgs.python3.withPackages (ps: [ ps.pefile ]))
    ];
  }
  ''
    mkdir -p $out
    ln -s ${config.system.build.image}/${config.image.fileName} $out/${config.image.fileName}
    esp=$(jq -e '.[] | select(.type == "esp") | .offset' \
      ${config.system.build.image}/repart-output.json)
    python3 ${manifest} \
      ${config.system.build.image}/${config.image.fileName} ${uki} "$esp" > $out/offsets.json
  ''
