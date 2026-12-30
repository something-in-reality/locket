# The guests of a host: virtual machines that are hosts of the locket, which this host runs.
#
# On NixOS, systemd runs them. The first start makes the disk from the image, with the credential of the guest. On
# nix-darwin, the app Hypervisor runs them, from a disk that its user has written.
{
  isDarwin,
  # Returns the definitions of the partitions of the image for a guest.
  definitionsFor,
}:
{
  config,
  lib,
  options,
  pkgs,
  ...
}:
let
  inherit (config.services.locket) guests;
  size =
    description:
    lib.mkOption {
      inherit description;
      type = lib.types.ints.positive;
    };
in
{
  options.services.locket.guests = lib.mkOption {
    description = ''
      The virtual machines that this host runs, by the names of their hosts. A change holds from the next start of the
      guest. The disk of one that is no longer declared remains, and NixOS stops the guest.
    '';
    default = { };
    example.vm = {
      memory = 4;
      cores = 2;
      disk = 40;
    };
    type = lib.types.attrsOf (
      lib.types.submodule {
        options = {
          memory = size "The memory in GiB.";
          disk = size "The size of the disk in GiB. A disk that is larger keeps its size.";
          cores = lib.mkOption {
            type = lib.types.nullOr lib.types.ints.positive;
            default = null;
            description = "The number of virtual CPUs, which the runner decides if it is not set.";
          };
        };
      }
    );
  };

  config =
    if isDarwin then
      {
        assertions = [
          {
            assertion = guests == { } || options.services ? hypervisor.guests;
            message = "a guest needs the app Hypervisor with its option `guests`: import `hypervisor.darwinModules.default`";
          }
          {
            assertion = lib.all (guest: guest.cores == null) (lib.attrValues guests);
            message = "Hypervisor gives each guest all but two cores of the Mac: remove `cores` from `services.locket.guests`";
          }
        ];
      }
      // lib.optionalAttrs (options.services ? hypervisor.guests) {
        services.hypervisor.guests = lib.mapAttrs (_: guest: {
          memory = "${toString guest.memory}GiB";
          disk_size = "${toString guest.disk}GiB";
        }) guests;
      }
    else
      lib.mkIf (guests != { }) {
        services.locket.secrets = lib.mapAttrs' (
          name: _: lib.nameValuePair "guests/${name}" { credential = name; }
        ) guests;

        systemd.additionalUpstreamSystemUnits = [ "systemd-vmspawn@.service" ];
        systemd.services = lib.mapAttrs' (
          name: guest:
          lib.nameValuePair "systemd-vmspawn@${name}" (
            let
              disk = "/var/lib/machines/${name}.raw";
            in
            {
              overrideStrategy = "asDropin";
              wantedBy = [ "multi-user.target" ];
              restartIfChanged = false;
              # The firmware finds only devices whose slot has power, and `systemd-vmspawn` adds the disk
              # to a slot with a power controller, which is off.
              environment.SYSTEMD_VMSPAWN_QEMU_EXTRA = "-global pcie-root-port.power_controller_present=off";
              path = [
                pkgs.dosfstools
                pkgs.e2fsprogs
                pkgs.mtools
                pkgs.qemu
              ];
              preStart = ''
                [ ! -e ${disk} ] || exit 0
                rm -f ${disk}.new
                systemd-repart --empty=create --size=auto --dry-run=no --offline=yes --seed=random \
                  --definitions=${definitionsFor name} ${disk}.new
                # The partition `esp` is the first.
                mmd -i ${disk}.new@@1M ::/loader/credentials
                mcopy -i ${disk}.new@@1M /run/secrets/guests/${name} ::/loader/credentials/locket-host.cred
                sync ${disk}.new
                mv ${disk}.new ${disk}
              '';
              serviceConfig = {
                ExecStart = [
                  ""
                  (lib.concatStringsSep " " [
                    "${config.systemd.package}/bin/systemd-vmspawn --quiet --register=yes --keep-unit --machine=${name}"
                    "--grow-image=${toString guest.disk}G --ram=${toString guest.memory}G"
                    (lib.optionalString (guest.cores != null) "--cpus=${toString guest.cores}")
                    "--network-user-mode --console=read-only --notify-ready=no --pass-ssh-key=no"
                  ])
                ];
                Restart = "always";
                RestartSec = 10;
                TimeoutStartSec = "infinity";
                # QEMU connects for the guest, and to the loopback address if the guest connects to its gateway. The
                # guest can use the resolver of systemd. The metadata server of a cloud has a link-local address, and at
                # Google Cloud also the last one.
                # r[provider.metadata]
                IPAddressDeny = "localhost 169.254.0.0/16 fe80::/10 fd20:ce::254";
                IPAddressAllow = "127.0.0.53";
              };
            }
          )
        ) guests;

        virtualisation.qemu.firmware.enable = true;
      };
}
