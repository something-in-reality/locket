# A machine of Google Cloud, `hosts.<host>.google-cloud`: an instance in a project of
# `accounts.google-cloud`.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  arm = types.strMatching "(a4x|c4a|n4a|t2a)-.*" // {
    description = "machine type with Arm processors (a4x, c4a, n4a or t2a)";
  };
in
{
  options = {
    project = mkOption {
      type = types.str;
      example = "acme";
      description = "The project the instance is created in, of `accounts.google-cloud`.";
    };

    zone = mkOption {
      type = types.str;
      example = "us-central1-a";
      description = "The instance's zone.";
    };

    machine-type = mkOption {
      type = arm;
      example = "c4a-standard-1";
      description = "The instance's machine type.";
    };

    disk = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "50GiB";
      description = "The size of the boot disk, a whole number of GiB; null for the image's.";
    };

    made = mkOption {
      internal = true;
      readOnly = true;
      default = {
        platform = "aarch64-linux";
        place = config.project;
        settings = { inherit (config) zone machine-type disk; };
      };
    };
  };
}
