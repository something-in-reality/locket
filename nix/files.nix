# File placement: palm resolved every file to an absolute dst, owner, group and
# the ancestor dirs to create — so this file decides no destinations. The file
# content is the symlink target in the pinned feature tree.
{ lib, tree }:
let
  # The dirs a set of files needs, each owned by its principal.
  dirRules =
    files:
    lib.unique (lib.concatMap (p: map (d: "d ${d} 0755 ${p.owner} ${p.group} -") p.dirs) files);
in
{
  # Plain files: root-owned symlinks into the store, ancestor dirs owned by
  # the tree's principal.
  placeModule = files: {
    systemd.tmpfiles.rules =
      dirRules files ++ map (p: "L+ ${p.dst} - - - - ${tree + "/${p.src}"}") files;
  };
}
