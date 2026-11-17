# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only, and compose alone sets them: `enable`; `input`, the host input build
# renders, which the module renders as TOML for `--config`; and `apps`, the directory of the
# host's components, `<name>.wasm` each, for `--apps`. The process binds the host's one endpoint
# under the key its credential's seed derives, from /boot/belmont, which systemd hands it as the
# credential `belmont`, and keeps its state in the unit's state directory, /var/lib/belmont.
# boot-complete.target requires the unit, so a boot whose process fails to start is not blessed and
# systemd-boot returns to the generation before.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };
in
{
  options.services.belmont = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host runs belmont.";
    };
    input = lib.mkOption {
      inherit (toml) type;
      readOnly = true;
      description = "The host input: the host's system, its apps, and the inputs of the roles the host holds.";
    };
    apps = lib.mkOption {
      type = lib.types.package;
      readOnly = true;
      description = "The directory of the host's components, `<name>.wasm` each.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      requiredBy = [ "boot-complete.target" ];
      before = [ "boot-complete.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # The nix that evaluates the builder's systems.
      path = [ config.nix.package ];
      serviceConfig = {
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos --config ${toml.generate "belmont.toml" cfg.input} --apps ${cfg.apps}";
        StateDirectory = "belmont";
        LoadCredential = "belmont:/boot/belmont";
        Restart = "on-failure";
      };
    };
  };
}
