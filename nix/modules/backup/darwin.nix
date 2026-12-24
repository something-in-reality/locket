# The backup of a Mac: the launchd daemons `locket-backup`, each hour, and `locket-backup-check`, each week,
# whose output is in /var/log/locket. The launcher runs them, whose permission for the whole disk (TCC) they
# then have, as the kernel does (../darwin.nix). A new Mac is restored by `locket-restore <folder>`.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  programs = import ./programs.nix { inherit config lib pkgs; };
  launcher = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.launcher;

  daemon = name: program: interval: {
    command = lib.escapeShellArgs [
      launcher
      (lib.getExe program)
    ];
    serviceConfig = {
      RunAtLoad = false;
      ProcessType = "Background";
      LowPriorityIO = true;
      Umask = 63;
      StartCalendarInterval = [ interval ];
      StandardOutPath = "/var/log/locket/${name}.log";
      StandardErrorPath = "/var/log/locket/${name}.log";
    };
  };
in
{
  imports = [ ./. ];

  config = lib.mkIf programs.runs {
    system.activationScripts.preActivation.text = ''
      install -d -m 0700 ${programs.cache}
    '';
    launchd.daemons = {
      locket-backup = daemon "locket-backup" programs.save { Minute = 17; };
      locket-backup-check = daemon "locket-backup-check" programs.check {
        Weekday = 1;
        Hour = 12;
        Minute = 47;
      };
    };
  };
}
