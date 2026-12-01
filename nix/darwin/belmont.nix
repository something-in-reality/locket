# services.belmont on a darwin host: the Mac's belmont process, the launchd daemon `belmont`, which
# runs as the host's primary user, `system.primaryUser`, serves ssh, logging in that user alone,
# opens the host's secrets below services.belmont.secrets, and switches the Mac to the system the cluster's log names for it;
# and the sudoers rule that lets that user run, without a password, the commands that switch the
# Mac's system, which belmont.switch-commands states as the process runs them.
#
# launchd runs services.belmont.launcher, which runs the process as its child. The launcher is
# then the responsible process of everything the process starts, an activation among them, so
# macOS's privacy permissions (TCC) are granted to the launcher: Full Disk Access, which
# nix-darwin's activation needs to update /Applications/Nix Apps outside a graphical session. A
# permission names its program by path and by the hash of its code, and the launcher's change
# with neither belmont nor the cluster's nixpkgs, so the permission is granted once.
{ self }:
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
  toml = pkgs.formats.toml { };
  others = lib.unique (
    map (file: file.owner) (lib.filter (file: file.owner != user) cfg.process.files)
  );
in
{
  options.services.belmont.secrets = lib.mkOption {
    type = lib.types.path;
    default = "${config.system.primaryUserHome}/Library/Application Support/belmont/secrets";
    defaultText = lib.literalExpression ''"''${config.system.primaryUserHome}/Library/Application Support/belmont/secrets"'';
    readOnly = true;
    internal = true;
    description = "The link to the directory the process opens the host's secrets into, each at `<owner>/<path>`.";
  };

  options.services.belmont.launcher = lib.mkOption {
    type = lib.types.package;
    default = self.packages.${pkgs.stdenv.hostPlatform.system}.launcher;
    defaultText = lib.literalExpression "belmont.packages.\${pkgs.stdenv.hostPlatform.system}.launcher";
    description = "The launcher launchd runs as the daemon `belmont`, which runs the host's process as its child: the program macOS's privacy permissions name.";
  };

  config = lib.mkMerge [
    {
      assertions = [
        {
          assertion = user != null;
          message = "missing `system.primaryUser`; set it";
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
      # The process runs as the primary user, and opens that user's secrets alone.
      assertions = [
        {
          assertion = others == [ ];
          message = "secrets declared for users ${lib.concatStringsSep ", " others} not permitted: the host's process opens those of `system.primaryUser`, `${user}`, alone";
        }
      ];

      # launchd starts the launcher at boot, once the store is mounted, and again whenever it
      # exits; the process's standard error, with sshd's log, is the user's
      # `~/Library/Logs/belmont.log`. `--config` is belmont.process as TOML: the managed files
      # whose rekeyed secrets the process opens below `--secrets`. An activation that changes the process's program
      # or configuration reloads the daemon, which launchd stops and starts.
      launchd.daemons.belmont = {
        command = lib.escapeShellArgs [
          (lib.getExe config.services.belmont.launcher)
          (lib.getExe config.services.belmont.package)
          "daemon"
          cfg.name
          "--config"
          (toml.generate "belmont.toml" cfg.process)
          "--secrets"
          config.services.belmont.secrets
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
