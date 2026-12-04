# lib.modules: the modules of `directory`, a directory of locket modules: each
# `<module>/nix/module.nix`, a NixOS module, and each `<module>/nix/darwin.nix`, a darwin module,
# by class. A module without either, and a directory that is absent, give none. Each is inert
# until its own options are set.
directory:
let
  entries = if builtins.pathExists directory then builtins.readDir directory else { };
  modules = builtins.filter (name: entries.${name} == "directory") (builtins.attrNames entries);
  found =
    file:
    builtins.concatMap (
      module:
      let
        path = "${directory}/${module}/nix/${file}";
      in
      if builtins.pathExists path then [ path ] else [ ]
    ) modules;
in
{
  nixos = found "module.nix";
  darwin = found "darwin.nix";
}
