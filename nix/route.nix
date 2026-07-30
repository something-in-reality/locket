# The reading rules for the pinned tree. `classed` routes a fragment's class
# halves — system. (every OS), nixos. (Linux) — and `select` turns one
# top-level selection into modules: leaf versus group is structural, not
# positional, and only Nix performs the features/ package lookup, because
# only Nix can resolve pkgs.${name}.
{ lib }:
rec {
  # Route a fragment's class halves. Unclassed keys fail loudly, by name.
  # Both halves are returned as imports, so the module system merges them —
  # lists concatenate and mkIf/mkForce keep the priority they were written
  # with.
  classed =
    raw:
    { pkgs, ... }@args:
    let
      apply = frag: if lib.isFunction frag then frag args else frag;
      unclassed = lib.filter (
        k:
        !(lib.elem k [
          "system"
          "nixos"
        ])
      ) (lib.attrNames raw);
    in
    if unclassed != [ ] then
      throw "a module has unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
    else
      {
        imports = [
          (apply (raw.system or { }))
          (apply (raw.nixos or { }))
        ];
      };

  # One selection from a root: `tree` is the pinned tree, `root` names the
  # vocabulary, `name` the entry. `convention` is the features/ rule — a
  # leaf's name resolves to pkgs.<name>.
  select =
    {
      tree,
      root,
      name,
      convention ? false,
    }:
    let
      dir = tree + "/${root}/${name}";
    in
    if !builtins.pathExists dir then
      throw "`${name}` is not in ${root}/ — the top level of a root is its vocabulary"
    else
      walk {
        inherit convention name;
        inherit dir;
      };

  # The structural rule, held at any depth: a directory whose only .nix is
  # default.nix (or none at all) is a leaf and takes its own name; one
  # holding several is a group — a subscription, importing every fragment
  # and subdirectory it holds. A leaf's subdirectories are implementation;
  # its default.nix imports what it wants. home/ and root/ are placement,
  # never modules, and are skipped wherever they sit.
  walk =
    {
      convention,
      dir,
      name,
    }:
    let
      entries = builtins.readDir dir;
      # `readDir` names each entry's own kind, and a link's own kind is
      # `"symlink"`: nix reads the link and offers no reading of what it points
      # at. So a link is a fragment when it is named one — `import` resolves it
      # — and refused by name otherwise, rather than walked as a subtree that
      # may turn out to be a file.
      named = kinds: lib.attrNames (lib.filterAttrs (_: kind: lib.elem kind kinds) entries);
      placement = [
        "home"
        "root"
      ];
      nixFiles = lib.filter (lib.hasSuffix ".nix") (named [
        "regular"
        "symlink"
      ]);
      links = lib.filter (l: !(lib.hasSuffix ".nix" l) && !(lib.elem l placement)) (named [ "symlink" ]);
      subdirs = lib.filter (d: !(lib.elem d placement)) (named [ "directory" ]);
      isLeaf = nixFiles == [ ] || nixFiles == [ "default.nix" ];
      packageModule =
        { pkgs, ... }:
        {
          environment.systemPackages = [
            (pkgs.${name}
              or (throw "feature leaf `${name}`: pkgs.${name} does not exist — in features/, a leaf's name is a package")
            )
          ];
        };
    in
    if links != [ ] then
      throw "${dir}: `${lib.head links}` is a link — a fragment is named `.nix` and a subtree is a directory, and nix reads neither through a link"
    else if isLeaf then
      lib.optional (nixFiles != [ ]) (classed (import (dir + "/default.nix")))
      ++ lib.optional convention packageModule
    else
      map (f: classed (import (dir + "/${f}"))) nixFiles
      ++ lib.concatMap (
        d:
        walk {
          inherit convention;
          dir = dir + "/${d}";
          name = d;
        }
      ) subdirs;
}
