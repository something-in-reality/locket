# The options of a locket's file, `locket.nix` or `chain/<name>.nix`. A key no option declares, or a value
# its type refuses, fails evaluation with the option's path and the file; what a host or an app names is
# `manifest`'s to check.
{
  config,
  lib,
  platforms,
  inputs,
  ...
}:
let
  inherit (lib) mkOption types;
  inherit (import ./types.nix lib)
    folder
    hostname
    name
    named
    providers
    user
    ;

  # `apps`, none of which has the name of a component of the release; refused otherwise.
  unreserved =
    apps:
    let
      taken = lib.attrNames (lib.intersectAttrs (import ../components.nix lib) apps);
    in
    lib.throwIf (taken != [ ]) "app name `${lib.head taken}` is reserved for locket" apps;

  own = providers "account";

  # The options of an account of `provider`: those of locket's own provider of the name, or else of the flake
  # input of it.
  account =
    provider:
    let
      input = inputs.${provider} or (throw "no flake input `${provider}` for `accounts.${provider}`");
      said =
        input.provider
          or (throw "the flake input `${provider}` has no `provider`, as `lib.provider` makes one");
    in
    {
      imports = [ (own.${provider} or said.account) ];
      options.resources = mkOption {
        type = types.attrsOf types.anything;
        internal = true;
        readOnly = true;
        description = "What the options mean: each resource that `${provider}` makes in the account, by its name, with its settings.";
      };
      options.storage = mkOption {
        type = types.attrsOf types.raw;
        default = { };
        internal = true;
        description = "The buckets that `${provider}` can make in the account, by the scheme of their URL, each with the bucket's settings.";
      };
    };

  # The host that `description` says the locket's one component of its kind runs on.
  one =
    example: description:
    mkOption {
      type = types.nullOr name;
      default = null;
      inherit example description;
    };
in
{
  options = {
    name = mkOption {
      type = name;
      example = "home";
      description = "The locket's name, from which each of its keys is derived: that of a file `chain/<name>.nix` is the file's.";
    };

    users = mkOption {
      type = types.listOf user;
      default = [ ];
      example = [ "user" ];
      description = "The users of each host that lists none of its own.";
    };

    storage = mkOption {
      type = types.nullOr (
        types.strMatching "file:///.+|[a-z0-9]+://[a-z0-9][a-z0-9._-]*[a-z0-9]"
        // {
          description = "URL of a folder or a bucket";
        }
      );
      default = null;
      example = "file:///srv/locket";
      description = "The URL of what keeps the locket's events and its hosts' backups: a bucket, such as `gs://<bucket>`, which the one account that says where makes, or a folder of the database's host, `file:///<folder>`, whose folder is an absolute path. With a bucket, what is deleted or overwritten by mistake can be had back for 30 days. With a folder, the events, their files and the backups are on one disk, and are lost with it, and no other host has a backup.";
    };

    relay = mkOption {
      type = types.nullOr hostname;
      default = null;
      example = "relay.example.org";
      description = "The hostname the locket's relay is served at, which every host's endpoint uses beside iroh's; null for iroh's alone.";
    };

    builder = one "server" "The host that makes what is declared: it builds the apps and the system of each host of its platform, and runs the providers of the accounts. A host of another platform builds its own system.";

    database = one "cloud" "The host that writes the log of the locket's events to `storage`.";

    proxy = one "cloud" "The host that faces the internet: it serves the hostnames, and each host's software and components reach the internet through it. Null for a locket that serves none.";

    hosts = mkOption {
      type = named "host" [
        ./host.nix
        { users = lib.mkDefault config.users; }
      ] { inherit platforms; };
      default = { };
      description = "The locket's hosts by name.";
    };

    apps = mkOption {
      type = named "app" [ ./app.nix ] { };
      apply = unreserved;
      default = { };
      description = "The locket's apps, each the flake input of its name.";
    };

    accounts = mkOption {
      type = types.submodule {
        # What the options of a flake input's provider are, its flake alone says.
        freeformType = types.attrsWith {
          placeholder = "provider";
          elemType = folder account // {
            getSubOptions = _: { };
          };
        };
        options = lib.mapAttrs (
          provider: _:
          mkOption {
            type = types.nullOr (folder account);
            default = null;
            example = lib.literalExpression "./accounts/${provider}";
            description = "The folder of the accounts of `${provider}`: `default.nix`, which has the options of each account by its name, and the sealed files `token.secret`, the token that the provider acts with, and `storage.secret`, the key that opens the locket's bucket, if one of the accounts makes it.";
          }
        ) own;
      };
      default = { };
      example = lib.literalExpression "{ cloudflare = ./accounts/cloudflare; }";
      description = "The accounts of each provider, by its name: one of locket's own, or the flake input of that name, which has the options of its accounts.";
    };
  };
}
