# 012-host: consumes deploy instructions from the log and switches the
# system. On the builder host it also consumes build instructions and pushes
# closures to the cache over attic's HTTP API — one daemon, the role a
# cluster fact.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  builder = config.cluster.builder or null == config.networking.hostName;
in
{
  # Root, no sandbox: its whole job is switching the system. Its log
  # connection is resilient, so no ordering on the network or the broker.
  systemd.services."012-host" = {
    description = "012 host agent";
    wantedBy = [ "multi-user.target" ];
    path = [
      pkgs.nix
      config.nix.package
    ];
    environment = lib.optionalAttrs builder {
      PALMD_BUILD = "1";
    };
    serviceConfig = {
      ExecStart = "${pkgs.palmd}/bin/012-host";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
