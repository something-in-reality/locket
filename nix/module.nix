# A module that a host lists by its path, or that of a user, `users/<user>` in the locket's directory, as modules of a
# system:
#
#   <module>.nix           NixOS's or nix-darwin's options
#   <module>/default.nix   the same, and in `nixos.nix` and `darwin.nix` those of one of the two
#   <module>/home/<path>   a file at <path> in the home of each user
#   <module>/root/<path>   a file at /<path> of the machine
#
# A file `<path>.secret` is sealed. It is opened in memory, below /run/secrets at `<path>`, or for a user
# at `users/<user>/<path>`, and a link to it is at the place of the file. A file below `root/run/secrets/`
# is there itself. The locket seals the files of its own directory alone, so a module elsewhere has none.
{ lib, directory }:
let
  memory = "/run/secrets";

  # `path` as a person has it: below the locket's directory, if it is there.
  shown = path: builtins.unsafeDiscardStringContext (lib.removePrefix "${directory}/" path);

  # The files below `<module>/<part>/`, each with its place there.
  files =
    module: part:
    let
      root = "${module}/${part}";
    in
    map (
      file:
      let
        below = builtins.unsafeDiscardStringContext (lib.removePrefix "${root}/" (toString file));
      in
      rec {
        name = shown "${root}/${below}";
        sealed =
          lib.hasSuffix ".secret" below
          && (
            lib.hasPrefix "${directory}/" root
            || throw "`${name}`: a sealed file is in the locket's own directory alone"
          );
        path = lib.removeSuffix ".secret" below;
        # What the file's place links to, given where it is opened.
        source =
          opened:
          if sealed then
            "${memory}/${opened}"
          else
            builtins.path {
              path = file;
              name = "source";
            };
      }
    ) (lib.optionals (builtins.pathExists root) (lib.filesystem.listFilesRecursive root));

  # Places a file in the home of each of `users`.
  home =
    users: file:
    lib.setDefaultModuleLocation file.name {
      hjem.users = lib.genAttrs users (user: {
        files.${file.path} = {
          source = file.source "users/${user}/${file.path}";
          # The link is made before its file is opened, where the machine starts.
          followSymlinks = lib.mkIf file.sealed false;
        };
      });
      locket.sealed = lib.optionalAttrs file.sealed (
        lib.genAttrs' users (user: lib.nameValuePair "users/${user}/${file.path}" file.name)
      );
    };

  # Places a file on a machine of `class`.
  root =
    class: file:
    let
      inherit (file) name path sealed;
      opened = lib.removePrefix "run/secrets/" path;
      source = file.source opened;
    in
    lib.setDefaultModuleLocation name (
      lib.optionalAttrs sealed { locket.sealed.${opened} = name; }
      // (
        if opened != path then
          if sealed then { } else throw "`${name}`: ${memory} has sealed files alone, `<path>.secret`"
        else if lib.hasPrefix "etc/" path then
          { environment.etc.${lib.removePrefix "etc/" path} = { inherit source; }; }
        else if class == "nixos" then
          { systemd.tmpfiles.settings.locket."/${path}"."L+".argument = source; }
        else
          throw "`${name}`: a module places files on a Mac below `root/etc/` and `root/run/secrets/` alone"
      )
    );
in
rec {
  # The modules at `path`: that of the file or of the folder, or of each file and folder in it where it is a folder of
  # modules.
  found =
    path:
    let
      children = builtins.readDir path;
      named =
        name: type:
        lib.optional (type == "directory" || lib.hasSuffix ".nix" name) (found "${path}/${name}");
    in
    if
      lib.hasSuffix ".nix" path
      || lib.any (part: children ? ${part}) [
        "default.nix"
        "nixos.nix"
        "darwin.nix"
        "home"
        "root"
      ]
    then
      [ path ]
    else
      lib.concatLists (lib.concatLists (lib.mapAttrsToList named children));

  # The modules of `module` for a system of `class`, "nixos" or "darwin", which has `users`.
  modules =
    class: users: module:
    let
      configured =
        if lib.hasSuffix ".nix" module then
          [ module ]
        else
          lib.filter builtins.pathExists [
            "${module}/default.nix"
            "${module}/${class}.nix"
          ];
    in
    map (file: lib.setDefaultModuleLocation (shown file) (import file)) configured
    ++ lib.optionals (users != [ ]) (map (home users) (files module "home"))
    ++ map (root class) (files module "root");

  # The sealed files that `module` has for a system that has `users`.
  sealed =
    users: module:
    let
      placed = lib.optionals (users != [ ]) (files module "home") ++ files module "root";
      parts = map (part: "${directory}/${module}/${part}/") [
        "home"
        "root"
      ];
      beside =
        lib.filter
          (file: lib.hasSuffix ".secret" file && !lib.any (part: lib.hasPrefix part (toString file)) parts)
          (
            lib.optionals (lib.pathIsDirectory "${directory}/${module}") (
              lib.filesystem.listFilesRecursive "${directory}/${module}"
            )
          );
    in
    map (file: file.name) (lib.filter (file: file.sealed) placed)
    ++ map (
      file: builtins.unsafeDiscardStringContext (lib.removePrefix "${directory}/" (toString file))
    ) beside;
}
