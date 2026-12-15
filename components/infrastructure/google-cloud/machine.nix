# A machine of Google Cloud, `hosts.<host>.machine.google-cloud`: an instance in a project of
# `accounts/google-cloud/`.
{ lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options = {
    account = mkOption {
      type = types.str;
      example = "acme";
      description = "The project the instance is created in, `accounts/google-cloud/<account>.toml`.";
    };

    zone = mkOption {
      type = types.str;
      example = "australia-southeast1-b";
      description = "The instance's zone.";
    };

    machine-type = mkOption {
      type = types.str;
      example = "c4a-standard-1";
      description = "The instance's machine type.";
    };

    disk = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "50GiB";
      description = "The size of the boot disk, a whole number of GiB; null for the image's.";
    };

    snapshots = mkOption {
      type = types.nullOr (
        types.submodule {
          options = {
            every = mkOption {
              type = types.str;
              example = "1d";
              description = "How often the boot disk is snapshotted.";
            };
            keep = mkOption {
              type = types.str;
              example = "14d";
              description = "How long each snapshot is kept.";
            };
          };
        }
      );
      default = null;
      description = "The schedule the boot disk is snapshotted on; null for none.";
    };
  };
}
