# A machine of Google Cloud, `hosts.<host>.google-cloud`: an instance in a project of
# `accounts.google-cloud`.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  # The families of machine types with Arm processors.
  arm = builtins.match "(a4x|c4a|n4a|t2a)-.*" config.machine-type != null;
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
      type = types.str;
      example = "c4a-standard-1";
      description = "The instance's machine type, whose family decides the host's platform.";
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
        platform = if arm then "aarch64-linux" else "x86_64-linux";
        machine = {
          account = config.project;
          inherit (config) zone machine-type disk;
        };
      };
    };
  };
}
