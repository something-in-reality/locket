# services.belmont on NixOS: the host's one belmont process, a systemd unit of `Type=notify`, and
# belmont-boot-check.service, the check a counted boot passes before systemd-boot blesses it.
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

  options.services.belmont.secrets = lib.mkOption {
    type = lib.types.path;
    default = "/run/belmont-secrets";
    readOnly = true;
    internal = true;
    description = "The link to the directory the process opens the host's secrets into, each at `<owner>/<path>`.";
  };

  config = {
    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      # The process opens the host's secrets before it notifies systemd, and each user's hjem
      # activation links that user's secrets to them, so each activation starts once they are
      # open. The process waits for no network: its endpoint binds every address and follows the
      # network as it comes up; it stops before the network does.
      before = map (user: "hjem-activate@${user}.service") config.belmont.users;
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
        # `--config` is belmont.process as TOML: the users ssh runs as, the managed files whose
        # rekeyed secrets it opens, and the roles. A change to anything else of the host leaves the
        # unit unchanged.
        ExecStart = utils.escapeSystemdExecArgs [
          (lib.getExe config.services.belmont.package)
          "daemon"
          "--config"
          (toml.generate "belmont.toml" config.belmont.process)
          "--secrets"
          config.services.belmont.secrets
        ];
        # A switch reloads the process, which rereads `--config`.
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
