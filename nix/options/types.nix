# The words of a locket's file, as option types.
lib:
let
  inherit (lib) types;

  label = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
  word = pattern: description: types.strMatching pattern // { inherit description; };
in
rec {
  # A locket's, a host's or an app's name: a DNS label.
  name = word label "name (lowercase letters, digits and `-`)";

  # A DNS name.
  hostname = word "([a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?[.])*[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?" "hostname";

  # A user's name, as `useradd` accepts it.
  user = word "[a-z_][a-z0-9_-]{0,31}" "user name";

  # A path below `modules/`.
  entry = word "[A-Za-z0-9_-][A-Za-z0-9._-]*(/[A-Za-z0-9_-][A-Za-z0-9._-]*)*" "path of a module below `modules/`, or of a folder of modules";

  # The module of each provider that declares options of `kind`, `infrastructure/<provider>/<kind>.nix`,
  # by provider.
  providers =
    kind:
    let
      module = provider: ../../infrastructure + "/${provider}/${kind}.nix";
      declares = provider: _: builtins.pathExists (module provider);
    in
    lib.mapAttrs (provider: _: module provider) (
      lib.filterAttrs declares (builtins.readDir ../../infrastructure)
    );

  # A folder whose `default.nix` is `{ <account> = { … }; }`, each account with the options of `module`.
  folder =
    module:
    let
      accounts = types.submodule {
        freeformType = types.attrsWith {
          placeholder = "account";
          elemType = types.submodule module;
        };
      };
    in
    lib.mkOptionType {
      name = "folder";
      description = "folder with a `default.nix`";
      check = path: types.path.check path && builtins.pathExists (path + "/default.nix");
      merge = loc: accounts.merge loc;
      inherit (accounts) getSubOptions;
    };

  # An attribute set of the submodule `modules`' values by name, shown as `<placeholder>`.
  named =
    placeholder: modules: specialArgs:
    types.attrsWith {
      inherit placeholder;
      elemType = types.submoduleWith {
        inherit specialArgs modules;
        shorthandOnlyDefinesConfig = true;
      };
    };
}
