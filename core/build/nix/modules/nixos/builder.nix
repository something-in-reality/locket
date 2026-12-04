# The unit `builder` on NixOS: `locket-builder` as a systemd service of its own user.
{ config, lib, ... }:
let
  cfg = config.locket.builder;
in
{
  config = lib.mkIf cfg.enable {
    users.users.locket-builder = {
      isSystemUser = true;
      group = "locket-builder";
    };
    users.groups.locket-builder = { };
    systemd.services.locket-builder = {
      description = "locket's builder";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = lib.getExe' cfg.package "locket-builder";
        User = "locket-builder";
        Group = "locket-builder";
        # The builder's blob store, and the running job's log and out-links.
        StateDirectory = "locket-builder";
        Restart = "always";
        RestartSec = "5s";
      };
    };
  };
}
