# The tree's layering, which nix/gate's step `tree` checks: each crate depends, as a library or to
# build, only on the crates of the trees listed in its row of nix/tree.toml. `metadata` is the
# file of `cargo metadata --format-version 1 --no-deps`, and `top` the workspace's directory, by
# which the metadata's paths begin. Evaluates to each arrow that nix/tree.toml does not list,
# `<crate> -> <crate>`, a line each, in order.
{ top, metadata }:
let
  inherit (builtins)
    any
    attrNames
    concatLists
    concatStringsSep
    dirOf
    elem
    filter
    fromJSON
    fromTOML
    head
    listToAttrs
    match
    readFile
    replaceStrings
    stringLength
    substring
    ;
  rows = fromTOML (readFile ./tree.toml);
  packages = (fromJSON (readFile metadata)).packages;
  # Whether the pattern `pattern` of nix/tree.toml, in which `*` matches any text, matches `path`.
  matches = pattern: path: match (replaceStrings [ "." "*" ] [ "\\." ".*" ] pattern) path != null;
  # `path` below `top`, as nix/tree.toml names a crate.
  relative = path: substring (stringLength top + 1) (stringLength path) path;
  # The patterns of the first row, by name, whose crate matches `directory`; none if no row does.
  allowed =
    directory:
    let
      found = filter (crate: matches crate directory) (attrNames rows);
    in
    if found == [ ] then [ ] else rows.${head found};
  refused =
    package:
    let
      directory = relative (dirOf package.manifest_path);
      linked = filter (
        dependency:
        dependency.path or null != null
        && elem dependency.kind [
          null
          "build"
        ]
      ) package.dependencies;
      targets = map (dependency: relative dependency.path) linked;
      unlisted = filter (
        target: target != directory && !any (pattern: matches pattern target) (allowed directory)
      ) targets;
    in
    map (target: "${directory} -> ${target}") unlisted;
  arrows = listToAttrs (
    map (arrow: {
      name = arrow;
      value = null;
    }) (concatLists (map refused packages))
  );
in
concatStringsSep "\n" (attrNames arrows)
