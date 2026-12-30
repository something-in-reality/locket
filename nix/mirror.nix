# A copy of the storage of the log, made every hour, on NixOS and nix-darwin.
#
# This module and the daemon share:
#
# - `/run/locket/mirror`: a socket that the daemon connects to `rclone serve sftp` on the log host.
# - `/var/lib/locket/saved/mirror`: the time and the size of the last copy, in JSON.
{ isDarwin }:
{ lib, pkgs, ... }:
let
  storage = pkgs.writeShellScript "storage" "exec ${lib.getExe pkgs.socat} STDIO UNIX:/run/locket/mirror";
  mirror = lib.getExe (
    pkgs.writeShellApplication {
      name = "mirror";
      runtimeInputs = [
        pkgs.coreutils
        pkgs.findutils
        pkgs.jq
        pkgs.rclone
      ];
      text = ''
        copy=/var/lib/locket/mirror saved=/var/lib/locket/saved/mirror
        mkdir -p $copy/deleted ''${saved%/*}
        # r[mirror.order]
        for part in '/log/**' '/blob/**' '/backup/*/snapshots/**' '/backup/*/index/**' '/backup/*/{config,keys/**,data/**}'; do
          rclone sync --config= --transfers 2 --checkers 2 --include "$part" --backup-dir "$copy/deleted/$(date +%F)" \
            :sftp,ssh=${storage},shell_type=none,known_hosts_file=none: $copy/storage
        done
        find $copy/deleted -mindepth 1 -maxdepth 1 -ctime +30 -exec rm -rf {} +
        rclone size --config= --json $copy/storage | jq '{ time: (now | floor), size: .bytes }' > $saved.new
        mv $saved.new $saved
      '';
    }
  );
in
if isDarwin then
  {
    launchd.daemons.mirror = {
      script = "exec ${mirror} > /var/log/mirror.log 2>&1";
      serviceConfig.StartCalendarInterval = [ { Minute = 30; } ];
    };
  }
else
  {
    systemd.services.mirror = {
      description = "Copies the storage of the log";
      serviceConfig.Type = "oneshot";
      serviceConfig.ExecStart = mirror;
    };
    systemd.timers.mirror = {
      wantedBy = [ "timers.target" ];
      timerConfig.OnCalendar = "*:30";
      timerConfig.Persistent = true;
    };
  }
