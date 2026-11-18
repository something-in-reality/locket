# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only, and compose alone sets them: `enable`; `configuration`, the host's
# configuration build renders. The process's `--config` is what the process reads of it, as TOML:
# the users exec runs as, the managed files whose rekeyed secrets it opens, and the roles; a change
# to anything else of the host leaves the unit unchanged, and a switch reloads the process, which
# sends it SIGHUP. The process binds the host's one endpoint under the key its credential's seed
# derives, from /boot/belmont,
# which systemd hands it as the credential `belmont`. It keeps its state in the unit's state
# directory, /var/lib/belmont, and opens the host's secrets below /run/belmont-secrets.d, outside
# the unit's lifetime. The unit is of `Type=notify`: the process notifies systemd once it serves.
# boot-complete.target requires the unit, so a boot whose process fails to serve is not blessed. A
# process that fails five times in five minutes reboots the host, and after an entry's three
# boots systemd-boot boots the generation before. exec.nix holds the sessions of the users the
# configuration declares.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };
  process = toml.generate "belmont.toml" {
    inherit (cfg.configuration) users;
    files = builtins.filter (file: file ? secret) cfg.configuration.files;
    roles = cfg.configuration.roles or { };
  };
in
{
  imports = [ ./exec.nix ];

  options.services.belmont = {
    enable = lib.mkOption {
      type = lib.types.bool;
      readOnly = true;
      description = "Whether the host runs belmont.";
    };
    configuration = lib.mkOption {
      inherit (toml) type;
      readOnly = true;
      description = "The host's configuration: its system and the inputs of the roles it holds.";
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
        # The blob store keeps a file open per blob it writes, and the log's store and the daemon's
        # connections add their own. systemd leaves the soft limit at 1024 for programs that use
        # select(), which this one does not, and recommends a service that needs more raise it;
        # this is systemd's own hard limit, and the process exceeds the soft one installing a
        # closure of a few thousand paths.
        LimitNOFILE = 524288;
        Type = "notify";
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos serve --config ${process}";
        ExecReload = "${pkgs.coreutils}/bin/kill -HUP $MAINPID";
        StateDirectory = "belmont";
        LoadCredential = "belmont:/boot/belmont";
        Restart = "on-failure";
        RestartSec = "5s";
      };
    };
  };
}
