# The file `<name>.json` with a description that `locket` reads. It refers to the derivations and the other store paths in the
# description, so what keeps the file in the store keeps them, too.
name: value:
let
  json = builtins.toJSON value;
  # A file can refer to a derivation, and not to what is built from it.
  paths = builtins.mapAttrs (_: _: { path = true; }) (builtins.getContext json);
in
builtins.toFile "${name}.json" (
  builtins.appendContext (builtins.unsafeDiscardStringContext json) paths
)
