# services.locket on a darwin host: the Mac's locket process, the launchd daemon `locket`, which
# runs as the host's primary user, `system.primaryUser`, serves ssh, logging in that user alone,
# opens that user's secrets locket.secrets names, which locket.process holds, below
# services.locket.secrets, at `<user>/<name>` and read by it alone, and switches the Mac to the system the locket's log names for it;
# and the sudoers rule that lets that user run, without a password, the commands that switch the
# Mac's system, which locket.switch-commands states as the process runs them.
#
# launchd runs services.locket.launcher, which runs the process as its child. The launcher is
# then the responsible process of everything the process starts, an activation among them, so
# macOS's privacy permissions (TCC) are granted to the launcher: Full Disk Access, which
# nix-darwin's activation needs to update /Applications/Nix Apps outside a graphical session. A
# permission names its program by path and by the hash of its code, and the launcher's change
# with neither locket nor the locket's nixpkgs, so the permission is granted once.
{ self, configuration }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.locket;
  user = config.system.primaryUser;
  sudoers = config.security.sudo.extraConfig;
  toml = pkgs.formats.toml { };
in
{
  options.services.locket.secrets = lib.mkOption {
    type = lib.types.path;
    default = "${config.system.primaryUserHome}/Library/Application Support/locket/secrets";
    defaultText = lib.literalExpression ''"''${config.system.primaryUserHome}/Library/Application Support/locket/secrets"'';
    readOnly = true;
    internal = true;
    description = "The link to the directory the process opens the primary user's secrets into, each at `<user>/<name>`.";
  };

  options.services.locket.launcher = lib.mkOption {
    type = lib.types.package;
    default = self.packages.${pkgs.stdenv.hostPlatform.system}.launcher;
    defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.launcher";
    description = "The launcher launchd runs as the daemon `locket`, which runs the host's process as its child: the program macOS's privacy permissions name.";
  };

  config = lib.mkMerge [
    {
      # The process, `configuration`'s with locket.running, opening the primary user's secrets of
      # those locket.secrets names.
      locket.process =
        configuration.process
        // lib.optionalAttrs (config.locket.running != { }) { apps = config.locket.running; }
        // {
          secrets = {
            services = { };
            users = lib.genAttrs (lib.optional (user != null) user) (
              user: lib.intersectAttrs cfg.secrets (cfg.readable.users.${user} or { })
            );
          };
        };

      assertions = [
        {
          assertion = user != null;
          message = "missing `system.primaryUser`\nhelp: set `system.primaryUser`";
        }
      ];

      # nix-darwin's checks abort activation before /etc changes: sudo refuses to run while a file
      # of /etc/sudoers.d fails to parse.
      system.checks.text = lib.mkIf (sudoers != null) ''
        if ! /usr/sbin/visudo -c -f - < ${pkgs.writeText "sudoers" sudoers} > /dev/null; then
          printf >&2 'error: invalid `security.sudo.extraConfig`: rejected by visudo\n'
          exit 2
        fi
      '';
    }
    (lib.mkIf (user != null) {
      # launchd starts the launcher at boot, once the store is mounted, and again whenever it
      # exits; the process's standard error, with sshd's log, is the user's
      # `~/Library/Logs/locket.log`. `--config` is locket.process as TOML, with the rekeyed
      # secrets the process opens below `--secrets`. An activation that changes the
      # process's program or configuration reloads the daemon, which launchd stops and starts.
      launchd.daemons.locket = {
        command = lib.escapeShellArgs [
          (lib.getExe config.services.locket.launcher)
          (lib.getExe config.services.locket.package)
          "daemon"
          cfg.name
          "--config"
          (toml.generate "locket.toml" cfg.process)
          "--secrets"
          config.services.locket.secrets
        ];
        serviceConfig = {
          UserName = user;
          RunAtLoad = true;
          KeepAlive = true;
          StandardErrorPath = "${config.system.primaryUserHome}/Library/Logs/locket.log";
        };
      };

      security.sudo.extraConfig = ''
        ${user} ALL = (root) NOPASSWD: ${lib.concatStringsSep ", " cfg.switch-commands}
      '';
    })
  ];
}
