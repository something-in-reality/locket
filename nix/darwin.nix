# A nix-darwin host: the daemon `locket host`, its secrets, `sshd` for its logins, and how it switches to another system.
#
# This module and `locket` share:
#
# - `/var/lib/locket/credential/locket`: the credential of the host.
# - `locket host secrets <system>`: writes the secrets in `etc/locket/secrets.json` of the system to `/run/secrets`.
# - `/var/lib/locket/activating`: exists from the start of an activation until it has succeeded. The daemon starts
#   `locket-switch`, which activates the system of the profile `system`.
# - `/var/log/<name>.log`: what the daemon `<name>` prints. The end of it is the reason of a failure.
# - `/run/locket/backup` and `/var/lib/locket/backup.key`: the repository of the backup, a socket that the daemon makes, and
#   its password.
# - `/var/lib/locket/saved/backup`: the time and the size of the last backup, in JSON.
# - `$LOCKET_PUBLIC`, if it is set: the daemon accepts connections from outside the locket, for the addresses of all apps.
# - `$LOCKET_SSHD`: `sshd` serves each connection to this address, and accepts the key in `/etc/ssh/locket/authorized_keys`, a
#   file that the daemon writes, for every user. For a Unix socket, the `sshd` of macOS can't begin a session, as its audit
#   needs the address of the peer.
{
  packages,
  # Whether machines outside the locket can connect to the ports of HTTP, HTTPS and the relay.
  public,
}:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  daemon = "${lib.getExe' packages.default "locket"} host";
  launcher = lib.getExe packages.launcher;
  credential = "/var/lib/locket/credential";
  # Writes the secrets of a system. The daemon activates a system again whose secrets were missing.
  secrets = system: ''
    /usr/bin/install -d -m 0755 /run/secrets
    CREDENTIALS_DIRECTORY=${credential} ${daemon} secrets ${system} || echo "the secrets are not complete" >&2
  '';
  sshd = {
    SockNodeName = "127.0.0.1";
    SockServiceName = "23522";
  };

  # The programs that `services.restic.backups` makes in NixOS.
  repository = pkgs.writeShellScript "repository" "exec ${lib.getExe pkgs.socat} STDIO UNIX:/run/locket/backup";
  restic = pkgs.writeShellScriptBin "restic-state" ''
    exec ${lib.getExe pkgs.restic} --repo rclone:state --password-file /var/lib/locket/backup.key \
      --cache-dir /var/cache/restic-backups-state --option rclone.program=${repository} "$@"
  '';
  backup = pkgs.writeShellScript "backup" ''
    set -e
    exec > /var/log/restic-backups-state.log 2>&1
    PATH=${restic}/bin:$PATH
    restic-state cat config > /dev/null || restic-state init
    restic-state backup --group-by=host --exclude-caches --exclude=.config/locket --exclude=run/secrets --exclude=${credential} \
      ${lib.escapeShellArgs config.services.locket.state}
    restic-state forget --prune --group-by=host --keep-hourly 48 --keep-daily 14 --keep-weekly 4 --keep-monthly 6 --keep-tag keep
    mkdir -p /var/lib/locket/saved && cd /var/lib/locket/saved
    restic-state snapshots --json latest \
      | ${lib.getExe pkgs.jq} '{ time: (now | floor), size: .[0].summary.total_bytes_processed }' > backup.new
    mv backup.new backup
  '';
in
{
  imports = [ ./host-options.nix ];

  config = {
    launchd.daemons.locket = {
      # Each of 1,024 visitors has up to two open files. `SoftResourceLimits` would also limit the whole system.
      script = ''
        exec >> /var/log/locket.log 2>&1
        /usr/bin/install -d -m 0700 /run/locket /var/lib/locket
        ${secrets config.system.profile}
        ulimit -Sn 8192
        exec ${daemon}
      '';
      environment.CREDENTIALS_DIRECTORY = credential;
      environment.LOCKET_SSHD = "${sshd.SockNodeName}:${sshd.SockServiceName}";
      environment.LOCKET_PUBLIC = lib.mkIf public "1";
      environment.PATH = "${config.nix.package}/bin:${pkgs.coreutils}/bin:/usr/bin:/bin";
      serviceConfig.KeepAlive = true;
    };

    # The same in every system, so that an activation does not end it.
    launchd.daemons.locket-switch.serviceConfig.ProgramArguments = [
      launcher
      "/bin/sh"
      "-c"
      "cd /var/lib/locket && { touch activating && ${config.system.profile}/activate && rm activating; } > /var/log/locket-switch.log 2>&1"
    ];

    # nix-darwin's job sets `/run/current-system`, `/etc` and the keys of the keyboard at each start of the machine, after it
    # has checked that it can change the apps. `/bin/sh` waits for the volume with the launcher, and becomes the launcher.
    launchd.daemons.activate-system.serviceConfig = {
      ProgramArguments = lib.mkForce [
        "/bin/sh"
        "-c"
        "/bin/wait4path /nix/store && exec ${launcher} ${config.launchd.daemons.activate-system.command}"
      ];
      StandardErrorPath = "/var/log/activate-system.log";
    };

    launchd.daemons.locket-sshd.serviceConfig = {
      ProgramArguments = [
        "/usr/sbin/sshd"
        "-i"
        "-oAuthenticationMethods=publickey"
        "-oAuthorizedKeysFile=/etc/ssh/locket/authorized_keys"
      ];
      Sockets.Listeners = sshd;
      inetdCompatibility.Wait = false;
      StandardErrorPath = "/dev/null";
    };

    environment.systemPackages = lib.mkIf (config.services.locket.state != [ ]) [ restic ];
    launchd.daemons.restic-backups-state = lib.mkIf (config.services.locket.state != [ ]) {
      serviceConfig.ProgramArguments = [
        launcher
        "${backup}"
      ];
      serviceConfig.StartCalendarInterval = [ { Minute = 0; } ];
    };

    # After the users of the system exist, and before its daemons start.
    system.activationScripts.launchd.text = lib.mkBefore (secrets "$systemConfig");
  };
}
