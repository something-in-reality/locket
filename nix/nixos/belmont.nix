# services.belmont on NixOS: the host's one belmont process, a systemd unit of `Type=notify`, and
# belmont-boot-check.service, the check a counted boot passes before systemd-boot blesses it.
# sshd.nix holds what the process's sshd needs of the system, secrets.nix the host's secrets.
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
  imports = [
    ./sshd.nix
    ./secrets.nix
  ];

  config = {
    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      # The process reads none of the host's secrets, which belmont-secrets.service opens. It waits
      # for no network: its endpoint binds every address and follows the network as it comes up;
      # it stops before the network does.
      after = [ "network.target" ];
      # A switch that changes the unit restarts it in place, so the process is down for its
      # restart alone.
      stopIfChanged = false;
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
        # The process notifies systemd once it serves.
        Type = "notify";
        # `--config` is belmont.process as TOML less its secrets: the users ssh runs as, the
        # roles, and on the log's host the log's sealed seed. A change to anything else of the
        # host, a secret among them, leaves the unit unchanged.
        ExecStart = utils.escapeSystemdExecArgs [
          (lib.getExe config.services.belmont.package)
          "daemon"
          "--config"
          (toml.generate "belmont.toml" (config.belmont.process // { files = [ ]; }))
        ];
        # A switch reloads the process: its `SIGHUP` starts converge's reconcile over, which
        # observes the host again. The process reads `--config` at its start alone, and the reload
        # returns once the signal is sent.
        ExecReload = "${lib.getExe' pkgs.coreutils "kill"} -HUP $MAINPID";
        StateDirectory = "belmont";
        # The seed the host's endpoint key derives from.
        LoadCredential = "belmont:/boot/belmont";
        # The process also ends once it has handed the log over, and starts again without it.
        Restart = "always";
        RestartSec = "5s";
      };
    };

    # The check a counted boot passes before it is blessed: ordered after the process's start, it
    # succeeds while the process serves, and its failure reboots the host, which after an entry's
    # three boots boots the generation before. It stays active for the boot and a switch leaves it
    # alone, so it judges the boot and nothing after it; later failures restart the process alone.
    systemd.services.belmont-boot-check = {
      description = "belmont serves on this boot";
      requiredBy = [ "boot-complete.target" ];
      before = [ "boot-complete.target" ];
      wants = [ "belmont.service" ];
      after = [ "belmont.service" ];
      restartIfChanged = false;
      unitConfig.FailureAction = "reboot";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${lib.getExe' config.systemd.package "systemctl"} is-active --quiet belmont.service";
      };
    };
  };
}
