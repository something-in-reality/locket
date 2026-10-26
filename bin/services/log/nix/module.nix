# services.belmont-log: the cluster's log, on the host that holds the log role.
#
# Its options are read-only, and compose alone sets them, on every system: `enable`, and `input`,
# the access table build resolves from the lock, which the module renders as TOML for `--config`.
# systemd keeps the store in the unit's state directory, /var/lib/belmont-log, and hands the unit
# its endpoint key as the credential `endpoint-key`, from /run/belmont/keys/log, where the daemon
# writes it.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont-log;
  toml = pkgs.formats.toml { };
in
{
  options.services.belmont-log = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host serves the cluster's log.";
    };
    input = lib.mkOption {
      inherit (toml) type;
      readOnly = true;
      description = "The log's access table: the members, the cluster's endpoint, and each topic with its writers.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.belmont-log = {
      description = "belmont log";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      serviceConfig = {
        ExecStart = "${pkgs.belmont-log}/bin/belmont-log --config ${toml.generate "belmont-log.toml" cfg.input}";
        StateDirectory = "belmont-log";
        LoadCredential = "endpoint-key:/run/belmont/keys/log";
        DynamicUser = true;
        Restart = "on-failure";
      };
    };
  };
}
