# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only, and compose alone sets them: `enable`; `input`, the host input build
# renders, which the module renders as TOML for `--config`; and `apps`, the directory of the
# host's components, `<name>.wasm` each, for `--apps`. The process binds the host's one endpoint
# under the key its credential's seed derives, from /boot/belmont, which systemd hands it as the
# credential `belmont`. It keeps its state in the unit's state directory, /var/lib/belmont, and
# opens the host's secrets into its runtime directory, /run/belmont, kept across a restart. The
# unit is of `Type=notify`: the process notifies systemd once it serves, which is the confirmation
# a switch waits for. boot-complete.target requires the unit, so a boot whose process fails to
# serve is not blessed and systemd-boot returns to the generation before. exec's module serves the
# users the input declares.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };
  roles = cfg.input.roles or { };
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
    services.belmont.exec = {
      enable = true;
      users = map (user: user.name) (cfg.input.users or [ ]);
    };

    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      requiredBy = [ "boot-complete.target" ];
      before = [ "boot-complete.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # nix for the store and evaluation, git for the git inputs nix fetches as it evaluates,
      # systemd for the switch's transient unit, and the tunnel's connector on the provisioner's
      # host.
      path = [
        config.nix.package
        pkgs.git
        config.systemd.package
      ]
      ++ lib.optional (roles ? provisioner) pkgs.cloudflared;
      # A part that fails ends the process, which systemd restarts without a limit.
      unitConfig.StartLimitIntervalSec = 0;
      serviceConfig = {
        Type = "notify";
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos --config ${toml.generate "belmont.toml" cfg.input} --apps ${cfg.apps}";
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
