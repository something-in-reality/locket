# A project of Google Cloud, `accounts.google-cloud.<project>`: where the bucket is made that `storage` names as
# `gs://<bucket>`.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options = {
    buckets = mkOption {
      type = types.nullOr (
        types.submodule {
          options = {
            location = mkOption {
              type = types.str;
              example = "us-central1";
              description = "The bucket's location, a region or multi-region, which it never leaves.";
            };

            storage-class = mkOption {
              type = types.nullOr types.str;
              default = null;
              example = "NEARLINE";
              description = "The bucket's default storage class, as Cloud Storage names it; null for `STANDARD`.";
            };
          };
        }
      );
      default = null;
      description = "Where the project makes the locket's bucket; null for a project that makes none.";
    };
  };

  config = {
    resources = { };
    storage = lib.optionalAttrs (config.buckets != null) { gs = config.buckets; };
  };
}
