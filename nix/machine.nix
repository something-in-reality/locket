# A host's `machine`, as the locket's file configures it: one vendor, with that vendor's options.
# `google-cloud` creates a machine in an account of `accounts/google-cloud/`; `hypervisor` creates
# a guest on a Mac of the locket, its `host`. Locket declares both vendors. A vendor or a key that
# is not declared fails the evaluation, which names the option's path.
#
#   import ./machine.nix { inherit lib; } <file> <host> <machine>
#
# returns the machine as the command reads it: `{ vendor; account; settings; }` for a vendor's
# account, or `{ vendor; host; settings; }` for a host of the locket, with `settings` the vendor's
# other options that are set.
{ lib }:
let
  inherit (lib) mkOption types;

  # A size in a binary unit, as `12GiB`.
  size = types.strMatching "[0-9]+ ?[KMGT]iB";

  option = type: mkOption { inherit type; };
  optional =
    type:
    mkOption {
      type = types.nullOr type;
      default = null;
    };

  vendors = {
    google-cloud = {
      account = option types.str;
      zone = option types.str;
      machine-type = option types.str;
      disk = optional types.str;
      snapshots = optional (
        types.submodule {
          options = {
            every = option types.str;
            keep = option types.str;
          };
        }
      );
    };
    hypervisor = {
      host = option types.str;
      memory = option size;
      disk = option size;
    };
  };

  machine = types.attrTag (
    lib.mapAttrs (_: options: option (types.submodule { inherit options; })) vendors
  );

  # `value` without the module system's own attribute and the options not set.
  set =
    value:
    if lib.isAttrs value then
      lib.mapAttrs (_: set) (lib.filterAttrs (name: option: name != "_module" && option != null) value)
    else
      value;
in
file: host: value:
let
  evaluated =
    (lib.evalModules {
      modules = [
        { options.hosts.${host}.machine = mkOption { type = machine; }; }
        {
          _file = file;
          hosts.${host}.machine = value;
        }
      ];
    }).config.hosts.${host}.machine;
  vendor = lib.head (lib.attrNames evaluated);
  options = set evaluated.${vendor};
  key = if options ? host then "host" else "account";
in
{
  inherit vendor;
  ${key} = options.${key};
  settings = removeAttrs options [ key ];
}
