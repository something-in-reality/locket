# A project of Google Cloud, `accounts.google-cloud.<project>`: where the buckets of hosts'
# services are created.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.buckets = mkOption {
    type = types.nullOr (
      types.submodule {
        options = {
          location = mkOption {
            type = types.str;
            example = "us-central1";
            description = "The buckets' location, a region or multi-region.";
          };

          storage-class = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "NEARLINE";
            description = "The buckets' default storage class, as Cloud Storage names it; null for `STANDARD`.";
          };
        };
      }
    );
    default = null;
    description = "Where the project creates the buckets of hosts' services; null to create none.";
  };

  config.resources = lib.optionalAttrs (config.buckets != null) { inherit (config) buckets; };
}
