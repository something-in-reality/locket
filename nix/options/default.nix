# The options of a locket: of `locket.nix`, and of each host's file `hosts/<host>.nix` and each
# vendor's `accounts/<vendor>.nix`, which are `hosts.<host>` and `accounts.<vendor>`. A key no option
# declares, or a value its type refuses, fails evaluation with the option's path; what spans files
# is `manifest`'s to check.
{ lib, platforms, ... }:
let
  inherit (lib) mkOption types;

  # The host that `description` says the locket's one component of its kind runs on.
  one =
    example: description:
    mkOption {
      type = types.nullOr name;
      default = null;
      inherit example description;
    };
  inherit (import ./types.nix lib)
    name
    hostname
    named
    accounts
    ;
in
{
  options = {
    name = mkOption {
      type = name;
      example = "home";
      description = "The locket's name, from which its key is derived.";
    };

    relay = mkOption {
      type = types.nullOr hostname;
      default = null;
      example = "relay.example.org";
      description = "The hostname the locket's relay is served at, which every host's endpoint uses beside iroh's; null for iroh's alone.";
    };

    builder = one "server" "The host that makes what is declared: it builds the apps and the system of each host of its platform, and runs the providers of the vendors' accounts. A host of another platform builds its own system.";

    database = one "cloud" "The host that keeps the locket's events, on its own disk.";

    proxy = one "cloud" "The host that faces the internet: it serves the hostnames, and each host's software and components reach the internet through it. Null for a locket that serves none.";

    hosts = mkOption {
      type = named "host" ./host.nix { inherit platforms; };
      default = { };
      description = "The locket's hosts by name, each its file `hosts/<host>.nix`.";
    };

    apps = mkOption {
      type = named "app" ./app.nix { };
      default = { };
      description = "The locket's apps, each the flake input of its name.";
    };

    accounts = mkOption {
      type = accounts;
      default = { };
      example = {
        cloudflare."example.org" = { };
      };
      description = "Each vendor's accounts by name, with the vendor's options, each vendor's its file `accounts/<vendor>.nix`; the vendor's token is the sealed file `accounts/<vendor>/token.secret`.";
    };
  };
}
