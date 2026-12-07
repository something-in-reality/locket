# The daemon on a Mac: `locket-daemon`, the host's one locket process, the launchd daemon `locket`
# running as root. Its state directory is /Library/Application Support/locket, mode 0755, which
# each activation creates before launchd starts the daemon, and which holds the host's credential
# at `locket`; it opens the secrets of locket.opened below
# services.locket.secrets at its start, each unit's credential at `units/<unit>`, and its standard
# error is /Library/Logs/locket.log.
#
# launchd runs services.locket.launcher, which runs the daemon as its child. The launcher is then
# the responsible process of everything the daemon starts, an activation among them, so macOS's
# privacy permissions (TCC) are granted to the launcher: Full Disk Access, which nix-darwin's
# activation needs to update /Applications/Nix Apps outside a graphical session. A permission
# names its program by path and by the hash of its code, and the launcher changes with neither
# locket nor the locket's nixpkgs, so the permission is granted once.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  toml = pkgs.formats.toml { };
in
{
  options.services.locket.launcher = lib.mkOption {
    type = lib.types.package;
    default = self.packages.${pkgs.stdenv.hostPlatform.system}.launcher;
    defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.launcher";
    description = "The launcher launchd runs as the daemon `locket`, which runs `locket-daemon` as its child: the program macOS's privacy permissions name.";
  };

  config = {
    system.activationScripts.preActivation.text = ''
      install -d -m 0755 "/Library/Application Support/locket"
    '';

    # launchd starts the launcher at boot, once the store is mounted, and again whenever it exits.
    # `--config` is the users ssh logs in, and the secrets the daemon opens below `--secrets` with
    # the store hosts the system names. An activation that changes the daemon's program
    # or configuration reloads the job, which launchd stops and starts.
    launchd.daemons.locket = {
      command = lib.escapeShellArgs [
        (lib.getExe config.services.locket.launcher)
        (lib.getExe' config.services.locket.package "locket-daemon")
        "--config"
        (toml.generate "locket.toml" { inherit (config.locket) users opened; })
        "--secrets"
        config.services.locket.secrets
      ];
      serviceConfig = {
        RunAtLoad = true;
        KeepAlive = true;
        StandardErrorPath = "/Library/Logs/locket.log";
      };
    };
  };
}
