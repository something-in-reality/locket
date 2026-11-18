# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only: `secrets` and `sessions`, the paths the module shares with the process,
# which it passes on the command line; and those compose alone sets, `enable` and `process`, the
# table of the host's configuration that build renders for the process. The process's `--config` is
# that table as TOML: the users exec runs as, the managed files whose rekeyed secrets it opens, and
# the roles; a change to anything else of the host leaves the unit unchanged, and a switch reloads
# the process, which sends it SIGHUP. The process binds the host's one endpoint under the key its
# credential's seed derives, from /boot/belmont, which systemd hands it as the credential `belmont`.
# It keeps its state in the unit's state directory, /var/lib/belmont, and opens the host's secrets
# below `secrets`' directory, outside the unit's lifetime. The unit is of `Type=notify`: the process
# notifies systemd once it serves. boot-complete.target requires belmont-boot-check.service, the
# boot's check that the process serves, as systemd-boot-check-no-failures.service is a check of its
# own: on a boot systemd counts, a process that fails to serve fails the check, which reboots the
# host and leaves the boot unblessed, and after an entry's three boots systemd-boot boots the
# generation before. The check runs once a boot, so after it a process that fails is restarted,
# without a limit and without a reboot. exec.nix holds the sessions of the users the process runs
# exec as.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };
in
{
  imports = [ ./exec.nix ];

  options.services.belmont = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host runs belmont.";
    };
    secrets = lib.mkOption {
      type = lib.types.path;
      default = "/run/belmont-secrets";
      readOnly = true;
      description = "The link to the directory the process opens the host's secrets into.";
    };
    sessions = lib.mkOption {
      type = lib.types.path;
      default = "/run/shpool";
      readOnly = true;
      description = "The directory that holds each user's shpool socket.";
    };
    process = lib.mkOption {
      inherit (toml) type;
      readOnly = true;
      description = "What the host's process reads: its users, its secrets and its roles.";
    };
  };

  config = lib.mkIf cfg.enable {
    # The belmont the system carries, which a host that switches to the system reads from its
    # toplevel: it records the switch's trial at the version this belmont reads.
    environment.etc."belmont/version".text = pkgs.belmont-nixos.version;

    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # nix-env for the switch's system profile, and systemd for its transient unit. The process
      # reaches the store through the daemon's socket alone.
      path = [
        config.nix.package
        config.systemd.package
      ];
      # A task that fails ends the process, which systemd restarts, however often.
      unitConfig.StartLimitIntervalSec = 0;
      serviceConfig = {
        # The blob store keeps a file open per blob it writes, and the log's store and the daemon's
        # connections add their own. systemd leaves the soft limit at 1024 for programs that use
        # select(), which this one does not, and recommends a service that needs more raise it;
        # this is systemd's own hard limit, and the process exceeds the soft one installing a
        # closure of a few thousand paths.
        LimitNOFILE = 524288;
        Type = "notify";
        ExecStart = lib.concatStringsSep " " [
          "${pkgs.belmont-nixos}/bin/belmont-nixos serve"
          "--config ${toml.generate "belmont.toml" cfg.process}"
          "--secrets ${cfg.secrets}"
          "--sessions ${cfg.sessions}"
        ];
        ExecReload = "${pkgs.coreutils}/bin/kill -HUP $MAINPID";
        StateDirectory = "belmont";
        LoadCredential = "belmont:/boot/belmont";
        Restart = "on-failure";
        RestartSec = "5s";
      };
    };

    # The check a counted boot passes before it is blessed: ordered after the process's start, it
    # succeeds while the process serves, and its failure reboots the host. It stays active for the
    # boot and a switch leaves it alone, so it judges the boot and nothing after it.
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
        ExecStart = "${config.systemd.package}/bin/systemctl is-active --quiet belmont.service";
      };
    };
  };
}
