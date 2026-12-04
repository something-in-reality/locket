# What a darwin host is of its configuration: its nix-darwin state version, system.stateVersion;
# its users, accounts of the Mac with their homes below /Users; and what the daemon opens below
# services.locket.secrets: the secrets its primary user reads of those locket.secrets names, and
# each unit's credential.
{
  config,
  lib,
  ...
}:
let
  cfg = config.locket;
in
{
  options.services.locket.secrets = lib.mkOption {
    type = lib.types.str;
    default = "/Library/Application Support/locket/secrets";
    readOnly = true;
    internal = true;
    description = "The link to the directory the daemon opens the host's secrets into: a user's at `<user>/<name>`, a unit's credential at `units/<unit>`.";
  };

  config = {
    system.stateVersion = cfg.state-version;
    users.users = lib.genAttrs cfg.users (user: {
      home = "/Users/${user}";
    });
    locket.opened = {
      services = { };
      users = lib.optionalAttrs (config.system.primaryUser != null) {
        ${config.system.primaryUser} = lib.intersectAttrs cfg.secrets (
          cfg.readable.users.${config.system.primaryUser} or { }
        );
      };
      units = lib.attrNames cfg.units;
    };
  };
}
