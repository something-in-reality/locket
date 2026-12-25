# The components of the release, each its crate's path by its name: each folder of the tree, or of one of its folders,
# that has a `component.nix`.
lib:
let
  within =
    path:
    lib.mapAttrsToList (name: _: "${path}${name}") (
      lib.filterAttrs (_: type: type == "directory") (builtins.readDir (../. + "/${path}"))
    );
  folders = within "";
  crates = lib.filter (path: builtins.pathExists (../. + "/${path}/component.nix")) (
    folders ++ lib.concatMap (folder: within "${folder}/") folders
  );
in
lib.listToAttrs (map (path: lib.nameValuePair (baseNameOf path) path) crates)
