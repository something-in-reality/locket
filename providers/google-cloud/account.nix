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
            number = mkOption {
              type = types.ints.positive;
              example = 123456789012;
              description = "The project's number, by which Google names it to each host: `gcloud projects describe <project>` prints it.";
            };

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
    # The id of the pool has 32 characters at most.
    storage = lib.optionalAttrs (config.buckets != null) {
      gs =
        locket:
        let
          inherit (config.buckets) number;
          pool = lib.substring 0 32 "locket-${locket}";
        in
        {
          audience = "//iam.googleapis.com/projects/${toString number}/locations/global/workloadIdentityPools/${pool}/providers/host-";
          settings = config.buckets // {
            inherit pool;
          };
        };
    };
  };
}
