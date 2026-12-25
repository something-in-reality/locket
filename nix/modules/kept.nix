# What of a host outlives a restart, and what of that the backup leaves out: `locket.state`, which the modules
# write, and `locket.kept`, which host.nix and the backup read.
#
# The folder of the locket's key, ~/.config/locket, is kept for each user of the host. It is left out of the
# backup in the home of every account of the machine, also where a module keeps a folder above it.
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  inherit (config.locket) kept users;

  # Whether `path` is at `folder` or below it, where `*` in a name of `folder` is any text.
  holds =
    folder: path:
    let
      names = lib.splitString "/" folder;
      parts = lib.splitString "/" path;
      text = name: lib.concatMapStringsSep ".*" lib.escapeRegex (lib.splitString "*" name);
      # The name before the first `/` is empty, which macOS takes for no regular expression.
      is = name: part: name == part || lib.hasInfix "*" name && builtins.match (text name) part != null;
    in
    lib.length names <= lib.length parts && lib.all lib.id (lib.zipListsWith is names parts);

  folder =
    types.addCheck (types.strMatching "(~[a-z0-9_-]*)?(/[^/*]+)+|!(~[a-z0-9_-]*)?(/[^/]+)+") (
      entry:
      lib.mutuallyExclusive (lib.splitString "/" entry) [
        "."
        ".."
      ]
    )
    // {
      description = "folder, `~/<path>`, `~<user>/<path>` or `/<path>`, with no `.` or `..` in it, and `!` in front where the backup leaves it out";
    };

  # The paths of an entry of `locket.state`, each with the entry.
  read =
    entry:
    let
      named = builtins.match "~([^/]*)(/.+)" (lib.removePrefix "!" entry);
      user = lib.head named;
      home =
        user:
        (config.users.users.${user}
          or (throw "`locket.state` has `${entry}`, and the host has no user `${user}`")
        ).home;
    in
    map (path: { inherit entry path; }) (
      if named == null then
        [ (lib.removePrefix "!" entry) ]
      else
        map (user: "${home user}${lib.last named}") (if user == "" then users else [ user ])
    );

  entries = lib.partition (entry: lib.hasPrefix "!" entry.entry) (
    lib.concatMap read config.locket.state
  );
  excluded = entries.right;
  saved = entries.wrong;
  globs = lib.filter (entry: lib.hasInfix "*" entry.path) excluded;

  # Every folder at which the command may have written the locket's key.
  keys = lib.mapAttrsToList (_: user: "${user.home}/.config/locket") (
    lib.filterAttrs (_: user: user.home != null) config.users.users
  );
in
{
  options.locket = {
    state = mkOption {
      type = types.listOf folder;
      default = [ ];
      example = [
        "~/.mozilla"
        "!~/.mozilla/firefox/*/storage/default/http*"
        "/var/lib/samba"
      ];
      description = "The folders that outlive a restart of a NixOS host, whose root is empty at each start, and that the backup saves: `~/<path>` in the home of each user of the host, `~<user>/<path>` in one user's, and `/<path>` elsewhere. The `StateDirectory` of a service is one without being named. With `!` in front, a folder is kept and the backup leaves it out; below a folder that is kept, `*` in a name is any text. `~/.cache` is on the disk too, emptied at each start and in no backup. A Mac keeps everything.";
    };

    kept = {
      mounted = mkOption {
        type = types.listOf types.str;
        internal = true;
        apply =
          paths:
          let
            folders = lib.unique paths;
          in
          lib.filter (path: !lib.any (folder: folder != path && holds folder path) folders) folders;
        description = "Each folder that outlives a restart, by its path, and none that is in another.";
      };
      apart = mkOption {
        type = types.listOf types.str;
        internal = true;
        default = [ ];
        description = "Each folder of `locket.kept.mounted`, or in one, that is on a filesystem of its own.";
      };
      excluded = mkOption {
        type = types.listOf types.str;
        internal = true;
        apply = lib.unique;
        description = "What the backup leaves out of `locket.kept.mounted`: paths, in whose names `*` is any text but `/`.";
      };
    };
  };

  config = {
    locket.state = [ "!~/.config/locket" ];

    locket.kept = {
      mounted = map (entry: entry.path) (saved ++ lib.subtractLists globs excluded);
      excluded =
        map (entry: entry.path) excluded
        ++ lib.filter (key: lib.any (folder: holds folder key) kept.mounted) keys;
    };

    assertions =
      map (glob: {
        assertion = lib.any (folder: holds folder glob.path) kept.mounted;
        message = "`locket.state` has `${glob.entry}`, and keeps no folder above it: a path with `*` leaves something out of a folder that is kept";
      }) globs
      ++ lib.concatMap (
        entry:
        map (left: {
          assertion = !holds left.path entry.path;
          message = "`locket.state` has `${entry.entry}` for the backup to save, and `${left.entry}` for it to leave out";
        }) excluded
      ) saved;
  };
}
