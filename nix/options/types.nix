# The words of a locket's file, as option types.
lib:
let
  inherit (lib) types;

  label = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
  word = pattern: description: types.strMatching pattern // { inherit description; };
in
{
  # A locket's, a host's, an app's or a module's name: a DNS label.
  name = word label "name (lowercase letters, digits and `-`)";

  # A DNS name.
  hostname = word "([a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?[.])*[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?" "hostname";

  # A user's name, as `useradd` accepts it.
  user = word "[a-z_][a-z0-9_-]{0,31}" "user name";

  # A module, `<module>`, or one of its parts, `<module>/<part>`.
  part = word "${label}(/${label})?" "`<module>` or `<module>/<part>`";

  # One vendor's options of `kind`, as `components/infrastructure/<vendor>/<kind>.nix` declares them for each
  # vendor that has them: `{ <vendor> = { … }; }`.
  vendor =
    kind:
    types.attrTag (
      lib.mapAttrs
        (
          vendor: _:
          lib.mkOption {
            type = types.submodule (../../components/infrastructure + "/${vendor}/${kind}.nix");
            description = "A ${kind} of `${vendor}`, which its provider creates.";
          }
        )
        (
          lib.filterAttrs (
            vendor: _: builtins.pathExists (../../components/infrastructure + "/${vendor}/${kind}.nix")
          ) (builtins.readDir ../../components/infrastructure)
        )
    );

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
