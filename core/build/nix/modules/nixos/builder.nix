# locket.builder: the core's unit `builder`, `locket-builder` as its own user, which takes the
# locket's jobs of the host's platform, builds them through the host's nix daemon and appends each
# run.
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
