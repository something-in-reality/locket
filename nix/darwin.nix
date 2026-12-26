# A nix-darwin host: the daemon `locket host`, its secrets, `sshd` for its logins, and how it switches to another system.
#
# This module and `locket` share:
#
# - `/var/lib/locket/credential/locket`: the credential of the host.
# - `locket host secrets <system>`: decrypts the secrets of the system into the directory `/run/secrets`.
# - `/var/lib/locket/activating`: exists from the start of an activation until it has succeeded. The daemon starts
#   `locket-switch`, which activates the system of the profile `system`.
# - `/var/log/<name>.log`: what the daemon `<name>` prints. The end of it is the reason of a failure.
# - `/run/locket/backup` and `/var/lib/locket/backup.key`: the repository of the backup, a socket that the daemon makes, and
#   its password.
# - `$LOCKET_SSHD`: `sshd` serves each connection to this address, and accepts the key in `/etc/ssh/locket/authorized_keys`, a
#   file that the daemon writes, for every user. For a Unix socket, the `sshd` of macOS can't begin a session, as its audit
#   needs the address of the peer.
{
  package,
  # The encrypted secrets, by their paths in `/run/secrets`.
  secrets,
  ...
}:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  daemon = "${lib.getExe' package "locket"} host";
  credential = "/var/lib/locket/credential";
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
    restic-state backup ${
      lib.escapeShellArgs (
        map (it: "--exclude=${it}") config.services.locket.exclude ++ config.services.locket.state
      )
    }
    restic-state forget --prune --keep-hourly 48 --keep-daily 14 --keep-weekly 4 --keep-monthly 6 --keep-tag keep
  '';
in
{
  imports = [ ./host-options.nix ];

  options.services.locket.launcher = lib.mkOption {
    type = lib.types.path;
    default = "/usr/bin/env";
    description = "The program that starts an activation and the backup, whose commands are its arguments. macOS grants Full Disk Access to it, by its path and its signature or hash.";
  };

  config = {
    launchd.daemons.locket = {
      script = ''
        exec >> /var/log/locket.log 2>&1
        /usr/bin/install -d -m 0700 /run/locket /run/secrets /var/lib/locket
        ${daemon} secrets ${config.system.profile}
        exec ${daemon}
      '';
      environment.CREDENTIALS_DIRECTORY = credential;
      environment.LOCKET_SSHD = "${sshd.SockNodeName}:${sshd.SockServiceName}";
      environment.PATH = "${config.nix.package}/bin:${pkgs.coreutils}/bin:/usr/bin:/bin";
      serviceConfig.KeepAlive = true;
    };

    # The same in every system, so that an activation does not end it.
    launchd.daemons.locket-switch.serviceConfig.ProgramArguments = [
      config.services.locket.launcher
      "/bin/sh"
      "-c"
      "cd /var/lib/locket && { touch activating && ${config.system.profile}/activate && rm activating; } > /var/log/locket-switch.log 2>&1"
    ];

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
        config.services.locket.launcher
        "${backup}"
      ];
      serviceConfig.StartCalendarInterval = [ { Minute = 0; } ];
    };

    # Before the daemons of the system start. The first line changes the system with its secrets.
    system.activationScripts.extraActivation.text = ''
      # ${toString (lib.attrValues secrets)}
      rm -rf /run/secrets && mkdir -m 0700 /run/secrets
      CREDENTIALS_DIRECTORY=${credential} ${daemon} secrets "$systemConfig" || true
    '';
  };
}
