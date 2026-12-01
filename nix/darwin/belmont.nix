# services.belmont on a darwin host: the Mac's belmont process, the launchd daemon `belmont`, which
# runs as the host's primary user, `system.primaryUser`, and serves exec, logging in that user
# alone; and the sudoers rule that lets that user run, without a password, the commands that switch
# the Mac's system, which belmont.switch-commands states as `belmont apply` runs them.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.belmont;
  user = config.system.primaryUser;
  sudoers = config.security.sudo.extraConfig;
in
{
  config = lib.mkMerge [
    {
      assertions = [
        {
          assertion = user != null;
          message = "a darwin host serves exec and runs its guests as its primary user; set `system.primaryUser`";
        }
      ];

      # nix-darwin's checks abort activation before /etc changes: sudo refuses to run while a file
      # of /etc/sudoers.d fails to parse.
      system.checks.text = lib.mkIf (sudoers != null) ''
        if ! /usr/sbin/visudo -c -f - < ${pkgs.writeText "sudoers" sudoers} > /dev/null; then
          printf >&2 'error: security.sudo.extraConfig fails to parse as sudoers, aborting activation\n'
          exit 2
        fi
      '';
    }
    (lib.mkIf (user != null) {
      # launchd starts the process at boot, once the store is mounted, and again whenever it
      # exits; its standard error, with sshd's log, is the user's `~/Library/Logs/belmont.log`.
      launchd.daemons.belmont = {
        command = lib.escapeShellArgs [
          (lib.getExe config.services.belmont.package)
          "daemon"
          cfg.name
        ];
        serviceConfig = {
          UserName = user;
          RunAtLoad = true;
          KeepAlive = true;
          EnvironmentVariables.RUST_LOG = "info";
          StandardErrorPath = "${config.system.primaryUserHome}/Library/Logs/belmont.log";
        };
      };

      security.sudo.extraConfig = ''
        ${user} ALL = (root) NOPASSWD: ${lib.concatStringsSep ", " cfg.switch-commands}
      '';
    })
  ];
}
