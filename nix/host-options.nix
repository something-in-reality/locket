# What the modules of a host state for `locket`, on NixOS and nix-darwin.
{ config, lib, ... }:
let
  list =
    description:
    lib.mkOption {
      inherit description;
      type = lib.types.listOf lib.types.str;
      default = [ ];
    };
in
{
  options.services.locket = {
    secrets = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            owner = lib.mkOption {
              type = lib.types.str;
              default = "root";
              description = "The user who can read the secret.";
            };
            generated = lib.mkOption {
              type = lib.types.nullOr lib.types.ints.unsigned;
              default = null;
              description = "Derives the value from the root key and this number.";
            };
            file = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              internal = true;
            };
          };
        }
      );
      default = { };
      example."mail/admin".generated = 1;
      description = "The secrets of this host, by their paths below `/run/secrets`.";
      # With one source for each value, as `locket` reads it.
      apply = lib.mapAttrs (
        name: secret:
        if (secret.generated == null) == (secret.file == null) then
          throw "secret `${name}`: seal its file, or set `generated`, and not both"
        else
          lib.filterAttrs (_: value: value != null) secret
      );
    };
    addresses = lib.mkOption {
      type = lib.types.attrsOf lib.types.port;
      default = { };
      example."mail.example.org" = 8080;
      description = ''
        The addresses of the services of this host that answer HTTP, and their ports at the loopback address. They
        are reached like the addresses of apps.
      '';
    };
    records = lib.mkOption {
      type = lib.types.listOf (lib.types.attrsOf lib.types.anything);
      default = [ ];
      description = "The DNS records of the services, with the fields of Cloudflare's API. One without a `type` has the addresses of the public hosts.";
    };
    state = list "The directories that the configuration and the log can't reproduce. The backup contains them.";
    exclude = list "The patterns of restic for files in these directories that the backup does not contain.";
  };

  # The secrets as `locket host secrets` reads them. A system with another secret is another system.
  config.environment.etc."locket/secrets.json".text = builtins.toJSON config.services.locket.secrets;
}
