# The parts of the declaration tree `infrastructure`, as lib.compose and lib.locket read them.
{ lib, infrastructure }:
rec {
  # One part of infrastructure, a `.nix` file or a directory, or one managed file, alone in the
  # store, so a system changes only with the files its configuration names; less a part's
  # `home/` tree, whose files are managed files with store copies of their own, and its
  # `secrets/`, which reach the system rekeyed through its process. The name is constant, since a
  # store name refuses the leading period a managed file's name may carry.
  source =
    path:
    let
      root = "${infrastructure}/${path}";
    in
    builtins.path {
      path = root;
      name = "source";
      filter =
        below: type:
        !(
          type == "directory"
          && lib.elem below [
            "${root}/home"
            "${root}/secrets"
          ]
        );
    };

  # The module of `class` of the part at `path`. A part is `{ inputs?; nixos?; darwin?; locket?;
  # }`: the module for NixOS hosts, for darwin hosts, and for the locket itself, and its `inputs`,
  # which locket writes into the locket's flake and each module receives as `inputs`. A part
  # that states no module of `class` gives none; any other key is refused by name.
  module =
    class: path:
    let
      file = import (source path);
      others = lib.subtractLists [ "nixos" "darwin" "locket" "inputs" ] (lib.attrNames file);
    in
    if others != [ ] then
      throw "unknown attributes in `${path}`: ${lib.concatStringsSep ", " others}\nhelp: use `inputs`, `nixos`, `darwin` or `locket`"
    else
      lib.setDefaultModuleLocation path (file.${class} or { });
}
