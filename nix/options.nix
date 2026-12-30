# The options of a locket's configuration.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;

  names =
    description:
    mkOption {
      inherit description;
      type = types.listOf types.str;
      default = [ ];
    };

  # The hosts of `owner`, each declared in `hosts`.
  pool =
    owner: description:
    mkOption {
      inherit description;
      type = types.nonEmptyListOf types.str;
      apply = map (
        host:
        if config.hosts ? ${host} then
          host
        else
          throw "${owner}: there is no host `${host}`: add `hosts.${host}`"
      );
    };
in
{
  options = {
    log = {
      hosts = pool "log" "The host that serves the log.";
      storage = mkOption {
        type = types.str;
        description = "The URL of the bucket or the directory that stores the log, such as `file:///var/lib/locket/log`.";
        example = "gs://example-log";
      };
      mirrors = pool "log" "The hosts that copy the storage every hour." // {
        type = types.listOf types.str;
        default = [ ];
      };
    };

    hosts = mkOption {
      description = "The hosts, by name.";
      type = types.attrsOf (
        types.submodule {
          options = {
            platform = mkOption {
              type = types.str;
              description = "The platform. That of a nix-darwin host ends in `-darwin`.";
              example = "aarch64-linux";
            };
            users = names "The files or directories in `users/` that the host imports.";
            modules = names "The files or directories in `modules/` that the host imports.";
            public = lib.mkEnableOption "connections from outside the locket: the host answers for the addresses of all apps";
          };
        }
      );
    };

    apps = mkOption {
      description = "The apps, by name. The component of an app is that of the flake input with its name.";
      default = { };
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            # The arguments of the app's parameters: a text, or the host on which the app runs programs as root.
            freeformType = types.attrsOf (
              types.either types.str (
                types.submodule {
                  options.root = mkOption { type = types.enum (lib.attrNames config.hosts); };
                }
              )
            );
            options.hosts = pool "app `${name}`" "The hosts that run the app.";
          }
        )
      );
    };

    providers = mkOption {
      description = "What makes resources at vendors, by name. The component of a provider is that of the flake input with its name, and `<name>.secret` is its token.";
      default = { };
      type = types.attrsOf (
        types.submodule {
          options = {
            accounts = mkOption {
              description = "The origins that receive the token, by the names of the component's accounts.";
              type = types.attrsOf types.str;
            };
            makes = mkOption {
              description = "`machines` are made before the log is opened, `records` before the hosts have the configuration, and `others` after them.";
              type = types.enum [
                "machines"
                "records"
                "others"
              ];
              default = "others";
            };
            resources = mkOption {
              description = "What the provider is given as the declared state.";
              type = types.json;
            };
          };
        }
      );
    };
  };
}
