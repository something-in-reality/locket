# The options of the vendors whose providers are a part of Locket. The type `Declared` of the component is the schema of an
# option, and contains the defaults.
{ config, lib, ... }:
let
  vendors = {
    cloudflare = {
      description = "`zones`, by domain, each with `settings`, `bots`, `records`, and `rules` by phase, with the names and values of the API of Cloudflare. `cloudflare.secret` is a token that can edit the zones.";
      example.zones."example.org".settings.min_tls_version = "1.2";
      accounts.api = "https://api.cloudflare.com";
      makes = "records";
    };
    github = {
      description = "`organizations`, each with `settings` and the roles of all `members`, and the settings of `repositories`, by owner and name, with the names and values of the API of GitHub. `github.secret` is a token of an owner.";
      example.repositories."example/notes".description = "Notes";
      accounts.api = "https://api.github.com";
    };
    google-cloud = {
      description = "A `project` with the `machines` of hosts, which are in `zone` and start from `image`, and with the bucket of `log.storage` and other `buckets`. A machine has a `type`, the size of its `disk` in GiB, the number of days for which daily `snapshots` are kept, and what is `allowed` by its firewall rule. `google-cloud.secret` is the key of a service account with the role Owner.";
      example = {
        project = "example";
        zone = "us-central1-a";
        image = "projects/example/global/images/locket";
        machines.server = {
          type = "c4a-standard-1";
          disk = 20;
        };
      };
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
  options = lib.mapAttrs (
    _: vendor:
    lib.mkOption {
      inherit (vendor) description example;
      type = lib.types.json;
      default = { };
    }
  ) vendors;
  config.providers = lib.mapAttrs (
    name: vendor:
    lib.mkIf (config.${name} != { }) (
      removeAttrs vendor [
        "description"
        "example"
      ]
      // {
        resources = config.${name} // vendor.resources or { };
      }
    )
  ) vendors;
}
