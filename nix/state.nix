# The state of a NixOS host: its directories, their backup by restic, and the restore of a new host.
#
# This module, `disk.nix` and the daemon share:
#
# - `/run/backup.socket`: `rclone` serves each connection, on the log host. The first line is the name of the host whose
#   repository it serves to restic. If it is empty, `rclone` serves the storage by SFTP, which can't change it.
# - `/run/locket/backup`: a socket that the daemon connects to the repository of this host.
# - `/run/locket/connected`: exists once the host has been connected.
# - `/var/lib/locket/backup.key`: the password of the repository.
# - `/var/lib/locket/saved/backup`: the time and the size of the last backup, in JSON.
# - `/var/lib/locket/new`: exists on the disk of the image until the state has been restored.
{
  config,
  lib,
  options,
  pkgs,
  ...
}:
let
  inherit (config.services.locket) state system users;
  new = "/var/lib/locket/new";
  # Where the disk with the state is mounted.
  disk = if config.fileSystems ? "/persist" then "/persist" else "/";

  # The first directory of each `StateDirectory`, by service.
  stateDirectories =
    lib.mapAttrs
      (
        _:
        { serviceConfig, ... }:
        map (
          it:
          "/var/lib/${
            lib.optionalString (serviceConfig.DynamicUser or false) "private/"
          }${lib.head (builtins.split "[:/]" it)}"
        ) (lib.concatMap (lib.splitString " ") (lib.toList serviceConfig.StateDirectory))
      )
      (
        lib.filterAttrs (_: it: it.enable && it.serviceConfig ? StateDirectory) (
          # Its script contains this list.
          removeAttrs config.systemd.services [ "restic-backups-state" ]
        )
      );

  # Calls `systemctl` for each service with state that runs and does not make the network.
  each = verb: ''
    for it in ${
      toString (
        lib.attrNames (lib.filterAttrs (_: it: lib.subtractLists system it != [ ]) stateDirectories)
      )
    }; do
      if systemctl -q is-active "$it" && ! systemctl show --property=Before "$it" | grep -q network; then
        systemctl ${verb} "$it"
      fi
    done
  '';
in
{
  imports = [ ./host-options.nix ];

  options.services.locket.system = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    internal = true;
    default = [
      "/var/lib/locket"
      "/var/lib/nixos"
      "/var/lib/systemd"
      "/var/log"
    ];
    description = "The directories of Linux and Locket, which survive a restart and are not in the backup.";
  };

  config = {
    services.locket.state =
      lib.subtractLists system (lib.concatLists (lib.attrValues stateDirectories))
      ++ lib.optional (options ? hjem) "/var/lib/hjem";

    environment.etc."locket/state".text = lib.concatLines state;
    services.restic.backups.state = {
      # Not `paths`: whether the service of the backup exists would depend on the services.
      dynamicFilesFrom = "cat /etc/locket/state";
      # r[backup.secrets]
      exclude =
        system
        ++ map (user: "${config.users.users.${user}.home}/.cache") users
        ++ [
          ".config/locket"
          "/run/secrets"
          "${config.boot.loader.efi.efiSysMountPoint}/loader/credentials"
        ];
      extraBackupArgs = [
        "--exclude-caches"
        "--group-by=host"
      ];
      repository = "rclone:state";
      passwordFile = "/var/lib/locket/backup.key";
      initialize = true;
      extraOptions = [
        "rclone.program=${pkgs.writeShellScript "repository" "exec ${lib.getExe pkgs.socat} STDIO UNIX:/run/locket/backup"}"
      ];
      # r[backup.consistent]
      backupPrepareCommand = each "freeze";
      backupCleanupCommand = each "thaw";
      pruneOpts = [
        "--group-by=host --keep-hourly 48 --keep-daily 14 --keep-weekly 4 --keep-monthly 6 --keep-tag keep"
      ];
      timerConfig = {
        OnCalendar = "hourly";
        Persistent = true;
      };
    };

    systemd.services = {
      restic-backups-state = {
        unitConfig.ConditionPathExists = "!${new}";
        postStart = ''
          mkdir -p /var/lib/locket/saved && cd /var/lib/locket/saved
          /run/current-system/sw/bin/restic-state snapshots --json latest \
            | ${lib.getExe pkgs.jq} '{ time: (now | floor), size: .[0].summary.total_bytes_processed }' > backup.new
          mv backup.new backup
        '';
      };

      # r[restore.repeat]
      locket-restore = {
        description = "Restores the newest backup of a new host";
        unitConfig.ConditionPathExists = new;
        path = [ "/run/current-system/sw" ];
        serviceConfig.Type = "oneshot";
        script = ''
          until [ -e /run/locket/connected ]; do sleep 1; done
          snapshots=$(restic-state snapshots --json) || {
            status=$?
            # There is no repository.
            [ "$status" = 10 ] || exit "$status"
            snapshots="[]"
          }
          if [ "$snapshots" != "[]" ]; then
            restic-state restore latest --target ${disk} --ownership-by-name
          fi
          sync --file-system ${disk}
          rm ${new}
          systemctl daemon-reload
          systemctl stop locket-restore.target locket-restore.timer
          systemctl start --no-block default.target
        '';
      };

      "backup@" = {
        path = [
          pkgs.jq
          pkgs.rclone
        ];
        # The storage of the log is in the credential of the log host.
        script = ''
          read -r host
          of() { jq --raw-output ".storage.$1 // empty" "$CREDENTIALS_DIRECTORY/locket"; }
          export RCLONE_GCS_BUCKET_POLICY_ONLY=true RCLONE_GCS_SERVICE_ACCOUNT_CREDENTIALS="$(of key)"
          storage=$(of url | sed 's|^gs://|:gcs:|; s|^file://||')
          [ -n "$host" ] || exec rclone serve sftp --stdio --config= --read-only --dir-cache-time 0 "$storage"
          exec rclone serve restic --stdio --config= "$storage/backup/$host"
        '';
        serviceConfig = {
          inherit (config.systemd.services.locket.serviceConfig) LoadCredential;
          StandardInput = "socket";
          StandardError = "journal";
        };
      };
    };
    systemd.sockets.backup = {
      wantedBy = [ "sockets.target" ];
      listenStreams = [ "/run/backup.socket" ];
      socketConfig = {
        Accept = true;
        SocketMode = "0600";
      };
    };

    # r[restore.first]
    systemd.generators.locket-restore = "${pkgs.writeShellScript "locket-restore" ''
      PATH=${
        lib.makeBinPath [
          pkgs.coreutils
          pkgs.findutils
          pkgs.gnugrep
        ]
      }
      [ -e ${new} ] || exit 0
      units=/etc/systemd/system
      ln -s $units/locket-restore.target "$2/default.target"
      mkdir "$1/locket-restore.target.wants"
      grep --files-with-matches '^Before=.*network' $units/multi-user.target.wants/* |
        xargs -r ln -s -t "$1/locket-restore.target.wants"
    ''}";
    systemd.targets.locket-restore = {
      description = "Restore of a new host";
      requires = [ "sysinit.target" ];
      after = [ "sysinit.target" ];
      wants = [
        "backup.socket"
        "locket.service"
        "locket-restore.timer"
        "sshd.socket"
        "systemd-bless-boot.service"
      ];
    };
    systemd.timers.locket-restore.timerConfig = {
      OnActiveSec = 0;
      OnUnitInactiveSec = "5min";
    };
  };
}
