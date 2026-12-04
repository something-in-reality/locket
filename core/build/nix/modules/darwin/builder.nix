# The unit `builder` on a Mac: `locket-builder` as the launchd daemon `locket-builder`, as root. It
# reads its credential at `units/builder` below services.locket.secrets, where the daemon places it
# at its start; until then it fails and launchd starts it again.
{ config, lib, ... }:
let
  cfg = config.locket.builder;
in
{
  config = lib.mkIf cfg.enable {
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
