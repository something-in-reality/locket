# locket.builder: the core's unit `builder`, on a host of either class, which takes the locket's
# jobs of the host's platform, builds them through the host's nix daemon and appends each run. The
# class's module runs `locket-builder` as the unit's service: a systemd service on NixOS, a launchd
# daemon on a Mac.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
{
  options.locket.builder = {
    enable = lib.mkEnableOption "the unit `builder`, which takes the locket's jobs of this host's platform and builds them";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.locket-builder;
      defaultText = lib.literalExpression "locket.packages.\${pkgs.stdenv.hostPlatform.system}.locket-builder";
      description = "The package whose `locket-builder` the unit runs.";
    };
  };

  config = lib.mkIf config.locket.builder.enable {
    locket.units.builder.service = "locket-builder";
  };
}
