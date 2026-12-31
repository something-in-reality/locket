# The options of the vendors whose providers are a part of Locket. The type `Declared` of the component is the schema of an
# option.
{
  config,
  lib,
  root,
  ...
}:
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
      description = "A `project` with the `machines` of hosts, which are in `zone`, and with the bucket of `log.storage` and other `buckets`. A machine has the `name` of its host by default, a `type`, the size of its `disk` in GiB, the number of days for which daily `snapshots` are kept, and what is `allowed` by its firewall rule, by default everything. UDP port 3341 is that of the locket. `image` is `packages.<platform>.image` of Locket in the project, and a new machine starts from it. Its host imports `nixosModules.disk`, or declares its file systems if it has another disk. `google-cloud.secret` is the key of a service account with the role Owner.";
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
  # r[provider.token]
  refuseToken =
    name:
    lib.throwIf (lib.pathExists "${root}/${name}.secret")
      "there is `${name}.secret`, and `${name}` declares nothing: declare it, or remove the file"
      false;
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
    lib.mkIf (config.${name} != { } || refuseToken name) {
      inherit (vendor) accounts;
      makes = vendor.makes or "others";
      resources = config.${name} // vendor.resources or { };
    }
  ) vendors;
}
