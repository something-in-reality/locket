# The backup of the state of a NixOS host by restic.
#
# This module and the daemon share:
#
# - `/run/backup.socket`: `rclone` serves restic each connection, on the log host. The first line is the name of the host whose
#   repository it is, which the daemon has authenticated.
# - `/run/locket/backup`: a socket that the daemon connects to the repository of this host.
# - `/var/lib/locket/backup.key`: the password of the repository.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (config.services.locket) state exclude;

  # The services whose files are a part of the state.
  services = lib.attrNames (
    lib.filterAttrs (
      _:
      { serviceConfig, ... }:
      lib.any (it: lib.elem "/var/lib/${it}" state) (lib.toList (serviceConfig.StateDirectory or [ ]))
    ) (removeAttrs config.systemd.services [ "restic-backups-state" ])
  );
  # Calls `systemctl` for each of them that runs.
  each =
    verb:
    "for it in ${toString services}; do ! systemctl -q is-active $it || systemctl ${verb} $it; done";
in
{
  imports = [ ./host-options.nix ];

  services.restic.backups.state = lib.mkIf (state != [ ]) {
    inherit exclude;
    paths = state;
    repository = "rclone:state";
    passwordFile = "/var/lib/locket/backup.key";
    initialize = true;
    extraOptions = [
      "rclone.program=${pkgs.writeShellScript "repository" "exec ${lib.getExe pkgs.socat} STDIO UNIX:/run/locket/backup"}"
    ];
    # r[backup.consistent]
    backupPrepareCommand = each "freeze";
    backupCleanupCommand = each "thaw";
    pruneOpts = [ "--keep-hourly 48 --keep-daily 14 --keep-weekly 4 --keep-monthly 6 --keep-tag keep" ];
    timerConfig.OnCalendar = "hourly";
  };

  systemd.sockets.backup = {
    wantedBy = [ "sockets.target" ];
    listenStreams = [ "/run/backup.socket" ];
    socketConfig = {
      Accept = true;
      SocketMode = "0600";
    };
  };
  systemd.services."backup@" = {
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
      exec rclone serve restic --stdio --config= "$storage/backup/$host"
    '';
    serviceConfig = {
      inherit (config.systemd.services.locket.serviceConfig) LoadCredential;
      StandardInput = "socket";
      StandardError = "journal";
    };
  };
}
