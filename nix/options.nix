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

  text =
    description: example:
    mkOption {
      inherit description example;
      type = types.str;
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
            # The arguments of the app's parameters.
            freeformType = types.attrsOf types.str;
            options.hosts = pool "app `${name}`" "The hosts that run the app.";
          }
        )
      );
    };

    google-cloud = mkOption {
      description = "The project of Google Cloud that contains the storage of the log and machines, if there is one. `google-cloud.secret` is the key of a service account with the role Owner.";
      default = null;
      type = types.nullOr (
        types.submodule {
          options = {
            project = text "The ID of the project." "example";
            zone = text "The zone of the machines." "us-central1-a";
            image = text "The image of Locket with which a new machine starts." "projects/example/global/images/locket-0-6-0";
            machines = mkOption {
              type = types.attrsOf types.str;
              description = "The machine types of the hosts that are machines of this project.";
              example.server = "c4a-standard-1";
            };
          };
        }
      );
    };

    cloudflare = mkOption {
      description = "The account at Cloudflare that contains the records, if there is one. `cloudflare.secret` is a token that can read `zones`, and edit their DNS, settings, configuration rules and cache rules.";
      default = null;
      type = types.nullOr (
        types.submodule {
          options.zones = names "The zones that belong to the locket. A record that nothing declares is deleted.";
        }
      );
    };
  };
}
