# The machine test of the backup, `nix build .#restore`: the host of restore/locket.nix in QEMU backs up what it
# keeps to a folder on its second disk, loses its first disk, and starts again with a new one. Its new system
# has nothing but its two first files, which the locket's key makes, and restores the rest by itself, and a service
# of it reads a sealed file each time. A host that has its disk restores nothing.
#
# It is what a host has but for this:
#
# - It boots its system from the store of the machine that runs the test, and its second disk begins empty.
# - It reaches no network.
# - Its command's `nix` evaluates nothing: it answers with what the driver evaluated of the flake, or the locket's
#   file alone where that is asked.
# - No timer starts its backup and the check of it: the test does.
#
# It is a package and no check, as `.#switching`, for the same reason.
{ self, inputs, ... }:
let
  inherit (inputs.nixpkgs) lib;

  linux = "aarch64-linux";
  outputs = self.lib.outputs { self = ./restore; };

  # The file of the machine that has what its command's nix prints.
  evaluation = "/etc/printed.json";

  extended = modules: (outputs.nixosConfigurations.machine.extendModules { inherit modules; }).config;

  # The host as it was before the locket had a storage.
  before = extended (tested ++ [ { locket.storage = lib.mkForce null; } ]);

  machine = extended (
    tested ++ [ { virtualisation.additionalPaths = [ before.system.build.toplevel ]; } ]
  );

  tested = [
    "${inputs.nixpkgs}/nixos/modules/virtualisation/qemu-vm.nix"
    "${inputs.nixpkgs}/nixos/modules/testing/test-instrumentation.nix"
    (
      { pkgs, ... }:
      {
        environment.systemPackages = [
          pkgs.rustic
          (lib.hiPrio (
            pkgs.writeShellApplication {
              name = "locket";
              runtimeInputs = [
                (pkgs.writeShellScriptBin "nix" ''
                  case "''${@: -1}" in
                    *.printed.locket) echo ${pkgs.writeText "locket.json" (builtins.toJSON evaluated.locket)} ;;
                    *) echo ${evaluation} ;;
                  esac
                '')
              ];
              text = ''exec ${lib.getExe self.packages.${linux}.default} "$@"'';
            }
          ))
        ];

        # A host's own command line, less the console `hvc0`, which the driver's shell uses.
        boot.kernelParams = lib.mkForce (
          lib.remove "console=hvc0" outputs.nixosConfigurations.machine.config.boot.kernelParams
        );
        # QEMU boots the kernel itself, and no entry of a boot loader is counted.
        boot.loader.systemd-boot.bootCounting.enable = lib.mkForce false;
        # The system profile, which an image has, names the system that runs.
        systemd.tmpfiles.settings.profile."/nix/var/nix/profiles/system".L.argument = "/run/current-system";
        systemd.timers = lib.genAttrs [ "locket-backup" "locket-backup-check" ] (_: {
          wantedBy = lib.mkForce [ ];
        });
        # A disk is one filesystem, and has no partition that grows.
        boot.initrd.systemd.repart.enable = lib.mkForce false;
        # An emulated machine beside other work takes minutes for its devices, one of which the driver talks to it by.
        systemd.settings.Manager.DefaultDeviceTimeoutSec = lib.mkForce 3600;
        boot.initrd.systemd.settings.Manager.DefaultDeviceTimeoutSec = lib.mkForce 3600;

        virtualisation = {
          diskImage = null;
          emptyDiskImages = [
            2048
            1024
            64
            64
          ];
          memorySize = 1536;
          cores = 2;
          graphics = false;
          restrictNetwork = true;
          fileSystems =
            lib.mapAttrs
              (mount: device: {
                inherit device;
                fsType = "ext4";
                autoFormat = true;
                neededForBoot = mount == "/persist";
              })
              {
                "/persist" = "/dev/vda";
                "/srv/locket" = "/dev/vdb";
                "/srv/photos" = "/dev/vdc";
                "/srv/library/films" = "/dev/vdd";
              };
        };
      }
    )
  ];

  # A new first disk, as an image has it: empty but for the file by which the host restores its backup.
  new =
    pkgs:
    pkgs.runCommand "new.qcow2"
      {
        nativeBuildInputs = [
          pkgs.e2fsprogs
          pkgs.qemu-utils
        ];
      }
      ''
        mkdir --parents root/var/lib/locket-restore
        touch root/var/lib/locket-restore/new
        mkfs.ext4 -q -E root_owner=0:0 -d root disk 2G
        qemu-img convert -O qcow2 disk $out
      '';

  evaluated = outputs.legacyPackages.${linux}.printed.value;

  # What the command reads of the flake, with the system that the machine runs.
  printed = evaluated // {
    hosts.machine = evaluated.hosts.machine // {
      system = {
        path = machine.system.build.toplevel.outPath;
        derivation = machine.system.build.toplevel.drvPath;
      };
    };
  };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isAarch64 {
        restore = pkgs.testers.runNixOSTest {
          name = "restore";
          globalTimeout = 4 * 3600;
          nodes = { };
          testScript = ''
            import datetime as dt
            import pathlib
            import re

            PRINTED = "${pkgs.writeText "printed.json" (builtins.unsafeDiscardStringContext (builtins.toJSON printed))}"

            NEW = "${new pkgs}"
            BEFORE = "${before.system.build.toplevel}"
            THIS = "${machine.system.build.toplevel}"

            machine = create_machine("${machine.system.build.vm}/bin/run-machine-vm", name="machine")
          ''
          + builtins.readFile ./restore/test.py;
        };
      };
    };
}
