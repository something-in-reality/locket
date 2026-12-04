# What a darwin host is of its configuration: its nix-darwin state version, system.stateVersion;
# its users, accounts of the Mac with their homes below /Users; and the secrets its users read of
# those locket.secrets names, which the daemon opens as the primary user, below
# services.locket.secrets.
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
    default = "${config.system.primaryUserHome}/Library/Application Support/locket/secrets";
    defaultText = lib.literalExpression ''"''${config.system.primaryUserHome}/Library/Application Support/locket/secrets"'';
    readOnly = true;
    internal = true;
    description = "The link to the directory the daemon opens the primary user's secrets into, each at `<user>/<name>`.";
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
      units = [ ];
    };
  };
}
