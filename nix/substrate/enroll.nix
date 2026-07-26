# The birth artifact: one NixOS system delivered as a UKI inside a GPT disk
# image. The image is the system — written to a USB stick or to the disk the
# machine keeps, it boots through the removable-media path
# (/EFI/BOOT/BOOT<arch>.EFI) with firmware and kernel and nothing between, and
# systemd-repart grows the root partition to the disk on first boot. Beside
# the raw image sits offsets.json: where the UKI and its cmdline region lie in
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
in
# `for` is the system the image boots on, `on` the system building it. When
# they differ the member daemon is cross-compiled; everything else builds for
# `for`, because the kernel, the initrd and the closure are all its bytes.
{
  for,
  on ? for,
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
        in
        {
          imports = [ "${modulesPath}/image/repart.nix" ];

          system.stateVersion = lib.trivial.release;
          # Until the first convergence, the machine has no name of its own —
          # its name is what the medium says it is.
          networking.hostName = "newborn";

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

          # Closure #1 arrives as blobs across the mesh, read through the
          # newborn's own face — the same substituter every grown member has.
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
          # path is what the firmware runs.
          boot.loader.grub.enable = false;
          boot.uki.settings.UKI.Cmdline = "@${cmdline}";

          # The medium is whatever the machine was handed: a USB stick, a
          # virtio disk on a hypervisor or a droplet, or the SATA/NVMe drive
          # the defaults already cover. x86_64 builds virtio as modules, so an
          # initrd without these never finds its own root.
          boot.initrd.availableKernelModules = [
            "uas"
            "virtio_blk"
            "virtio_mmio"
            "virtio_net"
            "virtio_pci"
            "virtio_scsi"
          ];

          # The root partition takes the rest of the medium on first boot, and
          # the filesystem follows it.
          boot.initrd.systemd.enable = true;
          boot.initrd.systemd.repart.enable = true;
          systemd.repart.partitions."10-root".Type = "root";
          fileSystems."/" = {
            device = "/dev/disk/by-partlabel/root";
            fsType = "ext4";
            autoResize = true;
          };

          image.repart = {
            name = "012-image-${for}";
            # OVMF cannot read an image of 4096-byte sectors.
            sectorSize = 512;
            partitions = {
              "10-esp" = {
                contents."/EFI/BOOT/BOOT${lib.toUpper pkgs.stdenv.hostPlatform.efiArch}.EFI".source =
                  "${config.system.build.uki}/${config.system.boot.loader.ukiFile}";
                repartConfig = {
                  Type = "esp";
                  Format = "vfat";
                  Label = "esp";
                  # Minimize misjudges vfat; aarch64 carries the larger kernel.
                  SizeMinBytes = if pkgs.stdenv.hostPlatform.isx86_64 then "64M" else "96M";
                };
              };
              "20-root" = {
                storePaths = [ config.system.build.toplevel ];
                repartConfig = {
                  Type = "root";
                  Format = "ext4";
                  Label = "root";
                  # `best` needs a loop device to shrink ext4, which a Nix
                  # build does not have; repart grows the root on first boot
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
