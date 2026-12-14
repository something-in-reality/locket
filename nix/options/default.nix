# The options of a locket's file, `locket.nix` or a chain's `chain/<name>.nix`. A key no option
# declares, or a value its type refuses, fails evaluation with the option's path; what spans files
# is `manifest`'s to check.
{ lib, platforms, ... }:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib)
    name
    hostname
    named
    vendor
    ;
in
{
  options = {
    name = mkOption {
      type = name;
      example = "home";
      description = "The locket's name, from which its key is derived. A chain's file is named by its file name.";
    };

    relay = mkOption {
      type = types.nullOr hostname;
      default = null;
      example = "relay.example.org";
      description = "The hostname the locket's relay is served at, which every host's endpoint uses beside iroh's; null for iroh's alone.";
    };

    bucket = mkOption {
      type = types.nullOr (vendor "bucket");
      default = null;
      example = {
        google-cloud = {
          account = "acme";
          bucket = "bodies";
        };
      };
      description = "The bucket the database keeps bodies in, which each host with the role `database` or `replica` writes; null to keep them on each such host's disk.";
    };

    hosts = mkOption {
      type = named "host" ./host.nix { inherit platforms; };
      default = { };
      description = "The locket's hosts.";
    };

    apps = mkOption {
      type = named "app" ./app.nix { };
      default = { };
      description = "The locket's apps, each the flake input of its name.";
    };
  };
}
