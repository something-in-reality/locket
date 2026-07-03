# palmd: consumes deploy instructions from the log and switches the system.
{
  pkgs,
  config,
  ...
}:
{
  # Root, no sandbox: palmd's whole job is switching the system. Its log
  # connection is resilient, so no ordering on irohd or the broker.
  systemd.services.palmd = {
    description = "012 pull daemon";
    wantedBy = [ "multi-user.target" ];
    path = [
      pkgs.nix
      config.nix.package
    ];
    serviceConfig = {
      ExecStart = "${pkgs.palmd}/bin/palmd";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
