# services.locket on NixOS: the host's one locket process, a systemd unit of `Type=notify`, and
# locket-boot-check.service, the check a counted boot passes before systemd-boot blesses it.
# sshd.nix holds what the process's sshd needs of the system.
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
  imports = [ ./sshd.nix ];

  options.services.locket.secrets = lib.mkOption {
    type = lib.types.path;
    default = "/run/locket-secrets";
    readOnly = true;
    internal = true;
    description = "The link to the directory the process opens the host's secrets into, each at `<owner>/<path>`.";
  };

  config = {
    systemd.services.locket = {
      description = "locket";
      wantedBy = [ "multi-user.target" ];
      # The process opens the host's secrets before it notifies systemd, and each user's hjem
      # activation links that user's secrets to them, so each activation starts once they are
      # open. The process waits for no network: its endpoint binds every address and follows the
      # network as it comes up; it stops before the network does.
      before = map (user: "hjem-activate@${user}.service") config.locket.users;
      after = [ "network.target" ];
      # nix-env for the switch's system profile, and systemd for its transient unit. The process
      # reaches the store through the daemon's socket alone.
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
        # The process notifies systemd once it serves and has opened the host's secrets.
        Type = "notify";
        # `--config` is locket.process as TOML: the users ssh runs as, the managed files whose
        # rekeyed secrets it opens, and the roles. A change to anything else of the host leaves the
        # unit unchanged.
        ExecStart = utils.escapeSystemdExecArgs [
          (lib.getExe config.services.locket.package)
          "daemon"
          "--config"
          (toml.generate "locket.toml" config.locket.process)
          "--secrets"
          config.services.locket.secrets
        ];
        # A switch reloads the process, which rereads `--config`.
        ExecReload = "${lib.getExe' pkgs.coreutils "kill"} -HUP $MAINPID";
        StateDirectory = "locket";
        # The seed the host's endpoint key derives from.
        LoadCredential = "locket:/boot/locket";
        # The process also ends once it has handed the log over, and starts again without it.
        Restart = "always";
        RestartSec = "5s";
      };
    };

    # The host's credential where the disk it booted carries none at /boot/locket: taken from the
    # file `locket` of the FAT volume labelled `locket`, a second disk of a Compute Engine
    # instance or a USB stick on a machine of its own, written to /boot/locket, and overwritten
    # and removed from the volume. A stamped disk never runs it.
    systemd.services.locket-credential = {
      description = "locket's credential from the volume labelled locket";
      wantedBy = [ "locket.service" ];
      before = [ "locket.service" ];
      requires = [ "boot.mount" ];
      after = [ "boot.mount" ];
      unitConfig.ConditionPathExists = "!/boot/locket";
      restartIfChanged = false;
      path = [
        config.systemd.package
        pkgs.util-linux
        pkgs.coreutils
      ];
      serviceConfig = {
        Type = "oneshot";
        PrivateTmp = true;
      };
      script = ''
        volume=/dev/disk/by-label/locket
        udevadm wait --timeout=120 "$volume"
        mkdir /tmp/volume
        mount -t vfat -o umask=0077 "$volume" /tmp/volume
        cp /tmp/volume/locket /boot/locket.new
        sync /boot/locket.new
        mv /boot/locket.new /boot/locket
        sync /boot
        shred --remove /tmp/volume/locket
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
