# The words of a locket's file, as option types.
lib:
let
  inherit (lib) types;

  label = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
  word = pattern: description: types.strMatching pattern // { inherit description; };

  # The module of each vendor that declares options of `kind`,
  # `components/infrastructure/<vendor>/<kind>.nix`, by vendor.
  declared =
    kind:
    lib.mapAttrs (vendor: _: ../../components/infrastructure + "/${vendor}/${kind}.nix") (
      lib.filterAttrs (
        vendor: _: builtins.pathExists (../../components/infrastructure + "/${vendor}/${kind}.nix")
      ) (builtins.readDir ../../components/infrastructure)
    );

  # The option of each vendor that declares options of `kind`, as
  # `components/infrastructure/<vendor>/<kind>.nix` declares them, by vendor.
  vendors =
    kind:
    lib.mapAttrs (
      vendor: module:
      lib.mkOption {
        type = types.submodule module;
        description = "A ${kind} of `${vendor}`, which its provider creates.";
      }
    ) (declared kind);
in
{
  # A locket's, a host's, an app's or a module's name: a DNS label.
  name = word label "name (lowercase letters, digits and `-`)";

  # A DNS name.
  hostname = word "([a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?[.])*[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?" "hostname";

  # The names an interface may be called with: each a name, or a prefix then `*`.
  names = types.listOf (word "[^*]+[*]?|[*]" "name, or a prefix then `*`");

  # A user's name, as `useradd` accepts it.
  user = word "[a-z_][a-z0-9_-]{0,31}" "user name";

  # A module, `<module>`, or one of its parts, `<module>/<part>`.
  part = word "${label}(/${label})?" "`<module>` or `<module>/<part>`";

  inherit vendors;

  # One vendor's options of `kind`: `{ <vendor> = { … }; }`.
  vendor = kind: types.attrTag (vendors kind);

  # Each vendor's accounts by name, `{ <vendor> = { <account> = { … }; }; }`, with the options
  # `components/infrastructure/<vendor>/account.nix` declares.
  accounts = types.submodule {
    options = lib.mapAttrs (
      vendor: module:
      lib.mkOption {
        type = types.attrsWith {
          placeholder = "account";
          elemType = types.submodule module;
        };
        default = { };
        description = "The accounts of `${vendor}` by name, which its provider keeps in the state they configure.";
      }
    ) (declared "account");
  };

  # An attribute set of the submodule `module`'s values by name, shown as `<placeholder>`.
  named =
    placeholder: module: specialArgs:
    types.attrsWith {
      inherit placeholder;
      elemType = types.submoduleWith {
        inherit specialArgs;
        shorthandOnlyDefinesConfig = true;
        modules = [ module ];
      };
    };
}
