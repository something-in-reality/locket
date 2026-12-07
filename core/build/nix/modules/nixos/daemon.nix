# The daemon on NixOS: `locket-daemon`, the host's one locket process, a systemd unit of
# `Type=notify`, linked at the system's toplevel; locket-credential.service, which places the host's credential at /boot/locket;
# and locket-boot-check.service, the check a counted boot passes before systemd-boot blesses it.
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  toml = pkgs.formats.toml { };
in
{
  config = {
    systemd.services.locket = {
      description = "locket";
      wantedBy = [ "multi-user.target" ];
      # The process reads none of the host's secrets, which locket-secrets.service opens. It starts
      # once the network is online, where dhcpcd holds an address and its routes, so a Compute
      # Engine instance's metadata server answers its first request; it stops before the network
      # does.
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # A switch that changes the unit restarts it in place, so the process is down for its
      # restart alone.
      stopIfChanged = false;
      # nix-env for the switch's system profile, and systemd's journalctl for the journal's
      # forwarder; systemd's manager it reaches over D-Bus. The process reaches the store through
      # the daemon's socket alone.
      path = [
        config.nix.package
        config.systemd.package
      ];
      # A task that fails ends the process, which systemd restarts, however often.
      startLimitIntervalSec = 0;
      serviceConfig = {
        # The blob store keeps a file open per blob it writes, and the log's store and the daemon's
        # connections add their own. systemd leaves the soft limit at 1024 for programs that use
        # select(), which this one does not, and recommends a service that needs more raise it;
        # this is systemd's own hard limit, and the process exceeds the soft one installing a
        # closure of a few thousand paths.
        LimitNOFILE = 524288;
        # The process notifies systemd once it serves.
        Type = "notify";
        # Its diagnostics reach the machine's console beside the journal, where the machine's
        # driver reads them of a host that never joins.
        StandardOutput = "journal+console";
        StandardError = "journal+console";
        # `--config`: the users ssh runs as. A change to anything else of the host, a secret among
        # them, leaves the unit unchanged.
        ExecStart = utils.escapeSystemdExecArgs [
          (lib.getExe' config.services.locket.package "locket-daemon")
          "--config"
          (toml.generate "locket.toml" {
            inherit (config.locket) users;
            opened = { inherit (config.locket.opened) stores; };
          })
        ];
        # A switch reloads the process: its `SIGHUP` starts converge's reconcile over, which
        # observes the host again. The process reads `--config` at its start alone, and the reload
        # returns once the signal is sent.
        ExecReload = "${lib.getExe' pkgs.coreutils "kill"} -HUP $MAINPID";
        StateDirectory = "locket";
        # The seed the host's endpoint key derives from.
        LoadCredential = "locket:/boot/locket";
        Restart = "always";
        RestartSec = "5s";
      };
    };

    # The system's own daemon at its toplevel, which the host's switch to the system runs.
    system.systemBuilderCommands = "ln -s ${lib.getExe' config.services.locket.package "locket-daemon"} $out/locket-daemon";

    # The host's credential where the disk it booted carries none at /boot/locket: taken from the
    # file `locket` of the FAT volume labelled `locket`, a second disk of a Compute Engine
    # instance or a USB stick on a machine of its own, written to /boot/locket, and overwritten
    # and removed from the volume. It waits for the volume only while /boot/locket is absent; at
    # every boot it removes from a volume present the copy of the credential /boot/locket holds,
    # which a boot that ended between the two steps left there.
    systemd.services.locket-credential = {
      description = "locket's credential from the volume labelled locket";
      wantedBy = [ "locket.service" ];
      before = [ "locket.service" ];
      requires = [ "boot.mount" ];
      after = [ "boot.mount" ];
      restartIfChanged = false;
      path = [
        config.systemd.package
        pkgs.util-linux
        pkgs.coreutils
        pkgs.diffutils
      ];
      serviceConfig = {
        Type = "oneshot";
        PrivateTmp = true;
      };
      script = ''
        volume=/dev/disk/by-label/locket
        if [ ! -e /boot/locket ]; then
          udevadm wait --timeout=120 "$volume"
        elif [ ! -e "$volume" ]; then
          exit 0
        fi
        mkdir /tmp/volume
        mount -t vfat -o umask=0077 "$volume" /tmp/volume
        if [ ! -e /boot/locket ]; then
          cp /tmp/volume/locket /boot/locket.new
          sync /boot/locket.new
          mv /boot/locket.new /boot/locket
          sync /boot
        fi
        if cmp -s /tmp/volume/locket /boot/locket; then
          shred --remove /tmp/volume/locket
        fi
        umount /tmp/volume
      '';
    };

    # The check a counted boot passes before it is blessed: ordered after the process's start, it
    # succeeds while the process serves, and its failure reboots the host, which after an entry's
    # three boots boots the generation before. It stays active for the boot and a switch leaves it
    # alone, so it judges the boot and nothing after it; later failures restart the process alone.
    systemd.services.locket-boot-check = {
      description = "locket serves on this boot";
      requiredBy = [ "boot-complete.target" ];
      before = [ "boot-complete.target" ];
      wants = [ "locket.service" ];
      after = [ "locket.service" ];
      restartIfChanged = false;
      unitConfig.FailureAction = "reboot";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${lib.getExe' config.systemd.package "systemctl"} is-active --quiet locket.service";
      };
    };
  };
}
