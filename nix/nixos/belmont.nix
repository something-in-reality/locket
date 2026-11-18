# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only, and compose alone sets them: `enable`; `input`, the host input build
# renders, which the module renders as TOML for `serve --config`. The process binds the host's one endpoint
# under the key its credential's seed derives, from /boot/belmont, which systemd hands it as the
# credential `belmont`. It keeps its state in the unit's state directory, /var/lib/belmont, and
# opens the host's secrets into its runtime directory, /run/belmont, kept across a restart. The
# unit is of `Type=notify`: the process notifies systemd once it serves. boot-complete.target
# requires the unit, so a boot whose process fails to serve is not blessed. A process that fails
# five times in five minutes reboots the host, and after an entry's three boots systemd-boot boots
# the generation before. exec.nix holds the sessions of the users the input declares.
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
  imports = [ ./exec.nix ];

  options.services.belmont = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host runs belmont.";
    };
    input = lib.mkOption {
      inherit (toml) type;
      readOnly = true;
      description = "The host input: the host's system and the inputs of the roles the host holds.";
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
      # nix-env for the switch's system profile, and systemd for its transient unit. The process
      # reaches the store through the daemon's socket alone.
      path = [
        config.nix.package
        config.systemd.package
      ];
      # A task that fails ends the process, which systemd restarts; the fifth start within five
      # minutes reboots the host instead.
      unitConfig = {
        StartLimitIntervalSec = "5min";
        StartLimitBurst = 5;
        StartLimitAction = "reboot";
      };
      serviceConfig = {
        Type = "notify";
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos serve --config ${toml.generate "belmont.toml" cfg.input}";
        StateDirectory = "belmont";
        RuntimeDirectory = "belmont";
        RuntimeDirectoryPreserve = "restart";
        LoadCredential = "belmont:/boot/belmont";
        Restart = "on-failure";
        RestartSec = "5s";
      };
    };
  };
}
