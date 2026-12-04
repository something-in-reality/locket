# locket.builder on a Mac: the core's unit `builder`, `locket-builder` as the launchd daemon
# `locket-builder`, which takes the locket's jobs of the Mac's platform, builds them through the
# Mac's nix daemon and appends each run. It runs as root and reads its credential at
# `units/builder` below services.locket.secrets, where the daemon places it at its start; until
# then it fails and launchd starts it again.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.builder;
in
{
  options.locket.builder = {
    enable = lib.mkEnableOption "the unit `builder`, which takes the locket's jobs and builds them";
    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.locket-builder;
      defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-builder";
      description = "The package whose `locket-builder` the unit runs.";
    };
  };

  config = lib.mkIf cfg.enable {
    locket.units.builder.service = "locket-builder";
    launchd.daemons.locket-builder = {
      command = lib.escapeShellArgs [
        (lib.getExe' cfg.package "locket-builder")
        "--credential"
        "${config.services.locket.secrets}/units/builder"
        "--state"
        "/Library/Application Support/locket-builder"
      ];
      serviceConfig = {
        RunAtLoad = true;
        KeepAlive = true;
        ThrottleInterval = 5;
        StandardErrorPath = "/Library/Logs/locket-builder.log";
      };
    };
  };
}
