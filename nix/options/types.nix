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

  # A size in bytes, which may be written in a binary unit.
  size =
    let
      unit = {
        K = 1024;
        M = 1048576;
        G = 1073741824;
        T = 1099511627776;
      };
      bytes =
        text:
        let
          parts = builtins.match "([0-9]+) ?([KMGT])iB" text;
        in
        lib.toInt (lib.head parts) * unit.${lib.last parts};
      written = types.strMatching "[0-9]+ ?[KMGT]iB" // {
        description = "size in a binary unit";
      };
    in
    types.coercedTo written bytes types.ints.positive;

  # Whether a module is given by where it is.
  located = it: builtins.isPath it || builtins.isString it && types.pathInStore.check it;

  # A file, a folder, or a module as NixOS and nix-darwin take it, whose text nobody else reads.
  module = types.raw // {
    description = "path such as `./modules/base`, or a module";
    check = it: located it || lib.isAttrs it || lib.isFunction it;
  };

  # The module of each provider of locket's own that declares options of `kind`,
  # `providers/<provider>/<kind>.nix`, by provider.
  providers =
    kind:
    let
      module = provider: ../../providers + "/${provider}/${kind}.nix";
      declares = provider: _: builtins.pathExists (module provider);
    in
    lib.mapAttrs (provider: _: module provider) (
      lib.filterAttrs declares (builtins.readDir ../../providers)
    );

  # A folder whose `default.nix` is `{ <account> = { … }; }`, each account with the options of the module that
  # `module` returns of the name of the folder's option: its `accounts`, and its `path`.
  folder =
    module:
    let
      accounts =
        loc:
        types.submodule {
          freeformType = types.attrsWith {
            placeholder = "account";
            elemType = types.submodule (module (lib.last loc));
          };
        };
    in
    lib.mkOptionType {
      name = "folder";
      description = "folder with a `default.nix`";
      check = path: types.path.check path && builtins.pathExists (path + "/default.nix");
      merge = loc: definitions: {
        accounts =
          let
            merged = (accounts loc).merge loc definitions;
            # A resource is `<account>/<name>`.
            slashed = lib.filter (lib.hasInfix "/") (lib.attrNames merged);
          in
          lib.throwIf (slashed != [ ])
            "`${lib.showOption loc}` has the account `${lib.head slashed}`, and an account's name has no `/`"
            merged;
        path = (lib.last definitions).value;
      };
      getSubOptions = loc: (accounts loc).getSubOptions loc;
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
