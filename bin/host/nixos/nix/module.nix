# services.belmont: the host's one belmont process, on every system.
#
# Its options are read-only, and compose alone sets them: `enable`, and `input`, the host input
# build renders, which the module renders as TOML for `--config`. The process binds the host's one
# endpoint under the key its credential's seed derives, from /boot/belmont, which systemd hands it
# as the credential `belmont`, and keeps its state in the unit's state directory, /var/lib/belmont.
# On the builder's host, each other platform the builder builds for runs under emulation.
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
      description = "The host input: the host's system, the cluster's topology, and the inputs of the roles the host holds.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.belmont = {
      description = "belmont";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # The nix that evaluates the builder's systems.
      path = [ config.nix.package ];
      serviceConfig = {
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos --config ${toml.generate "belmont.toml" cfg.input}";
        StateDirectory = "belmont";
        LoadCredential = "belmont:/boot/belmont";
        Restart = "on-failure";
      };
    };

    boot.binfmt.emulatedSystems = lib.filter (platform: platform != cfg.input.platform) (
      cfg.input.builder.platforms or [ ]
    );
  };
}
