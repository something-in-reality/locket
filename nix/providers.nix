# The option `providers`. The accounts that are declared in `accounts/` set the `resources`, and Locket has the rest for three
# vendors. The type `Declared` of a component is the schema of its resources.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;

  vendors = {
    cloudflare = {
      accounts.api = "https://api.cloudflare.com";
      makes = "records";
    };
    github.accounts.api = "https://api.github.com";
    google-cloud = {
      accounts = lib.genAttrs [ "compute" "iam" "storage" ] (name: "https://${name}.googleapis.com");
      makes = "machines";
      resources = {
        log = lib.mapNullable lib.head (builtins.match "gs://([^/]*).*" config.log.storage);
        log_hosts = config.log.hosts;
      };
    };
  };
in
{
  options.providers = mkOption {
    description = "What makes resources at vendors, by name. The component of a provider is that of the flake input with its name, and `accounts/<name>/token.secret` is its token.";
    default = { };
    type = types.attrsOf (
      types.submodule (
        { name, ... }:
        {
          options = {
            accounts = mkOption {
              description = "The origins that receive the token, by the names of the component's accounts.";
              type = types.attrsOf types.str;
              default =
                vendors.${name}.accounts
                  or (throw "`accounts/${name}`: Locket has no provider `${name}`: correct the name, or set `providers.${name}.accounts`");
            };
            makes = mkOption {
              description = "`machines` are made before the log is opened, `records` before the hosts have the configuration, and `others` after them.";
              type = types.enum [
                "machines"
                "records"
                "others"
              ];
              default = vendors.${name}.makes or "others";
            };
            resources = mkOption {
              description = "What the provider is given as the declared state: the attribute set in `accounts/<name>.nix` or `accounts/<name>/default.nix`.";
              type = types.json;
            };
          };
          config.resources = lib.mkIf (vendors ? ${name}.resources) vendors.${name}.resources;
        }
      )
    );
  };
}
