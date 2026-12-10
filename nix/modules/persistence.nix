# locket.persistence: what a NixOS host keeps across boots, one statement each consumer reads. The
# root is tmpfs and starts empty at each boot; impermanence binds each kept path from the same path
# under the pool, /pool. Its shape is impermanence's without the root: system `directories` and
# `files`, absolute, and `users.<name>.directories` and `files`, relative to the user's home.
# `cache`, at either level, are globs of kept paths that are cache: made anew where the host is
# created, and never copied off it. Every other kept path is state, which a backup module copies off the host and restores.
# A directory below another kept directory is held by the other's bind. Definitions from several
# modules merge.
#
# `repository` is the URL of the host's restic repository: `rest-server` serves it on loopback, at
# the host's name, over the container `locket:backup@1`. A module backs up to it with restic or
# rustic, its own schedule and its own password.
#
# A switch is refused while the pool holds data no kept path holds, as a system that stops keeping
# a path leaves it on the pool (`system.preSwitchChecks.locket-persistence`).
#
# Kept on every host: the host's own state, which a created host makes anew, so cache: the users'
# and groups' ids, systemd's timers and random seed, and the journal; and each systemd unit's
# StateDirectory=, under /var/lib/private for a unit of DynamicUser=.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket.persistence;

  paths =
    what: example:
    mkOption {
      type = types.listOf types.str;
      default = [ ];
      inherit example;
      description = "The ${what} the host keeps across boots.";
    };

  cache =
    relative:
    mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "**/target" ];
      description = "Globs of the paths kept ${relative} that are cache: made anew where the host is created, and never copied off it.";
    };

  # The port `rest-server` listens on: its setting `port`.
  restServerPort =
    (builtins.fromTOML (builtins.readFile ../../components/rest-server/component.toml)).settings.port;

  # The host's own state.
  own = [
    "/var/lib/nixos"
    "/var/lib/systemd"
    "/var/log"
  ];

  # Each unit's StateDirectory=, a list or a space-separated string, each entry less a `:` suffix.
  stateDirectories = lib.concatMap (
    service:
    let
      stated = service.serviceConfig.StateDirectory or [ ];
      entries = if builtins.isList stated then stated else lib.splitString " " stated;
      root = if service.serviceConfig.DynamicUser or false then "/var/lib/private" else "/var/lib";
    in
    map (entry: "${root}/${builtins.head (lib.splitString ":" entry)}") (
      lib.filter (entry: entry != "") entries
    )
  ) (lib.attrValues config.systemd.services);

  # Each path of `kept` but one below another of them.
  outermost = kept: lib.filter (path: !lib.any (other: lib.hasPrefix "${other}/" path) kept) kept;

  directories = outermost (lib.unique cfg.directories);
  files = lib.unique cfg.files;
  users = lib.mapAttrs (_: user: {
    directories = outermost (lib.unique user.directories);
    files = lib.unique user.files;
  }) cfg.users;
in
{
  options.locket.persistence = {
    directories = paths "directories, as absolute paths," [ "/var/lib/stalwart" ];
    files = paths "files, as absolute paths," [ "/etc/adjtime" ];
    cache = cache "as `directories` and `files`, absolute";
    users = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            directories = paths "directories, relative to the user's home," [ "notes" ];
            files = paths "files, relative to the user's home," [ ".gitconfig" ];
            cache = cache "of the user's home, relative to it";
          };
        }
      );
      default = { };
      description = "What the host keeps of each user's home, by the user's name.";
    };
    root = mkOption {
      type = types.str;
      readOnly = true;
      default = "/pool";
      description = "The pool, which holds each kept path at the same path below it.";
    };
    kept = mkOption {
      type = types.listOf types.str;
      readOnly = true;
      default =
        directories
        ++ files
        ++ lib.concatLists (
          lib.mapAttrsToList (
            name: user:
            map (path: "${config.users.users.${name}.home}/${path}") (user.directories ++ user.files)
          ) users
        );
      description = "Every path the host keeps, absolute, the users' below their homes.";
    };
    repository = mkOption {
      type = types.str;
      readOnly = true;
      default = "rest:http://127.0.0.1:${restServerPort}/${config.networking.hostName}/";
      description = "The URL of the host's restic repository, which `rest-server` serves on loopback over the container `locket:backup@1`: the repository a backup module hands restic or rustic.";
    };
  };

  config = {
    locket.persistence = {
      directories = own ++ stateDirectories;
      cache = own;
    };

    environment.persistence.${cfg.root} = {
      hideMounts = true;
      inherit directories files users;
    };

    # The refusal of a system whose pool holds data it does not keep, which `switch-to-configuration`
    # runs before it switches: each entry of each home, of /var/lib, and of /var but lib and what
    # holds no state, that no kept path is or holds, where it holds data: a file that is not empty,
    # or a link but one into the store, anywhere in its tree.
    system.preSwitchChecks.locket-persistence = ''
      root=${lib.escapeShellArg cfg.root}
      kept=(${lib.escapeShellArgs cfg.kept})
      keeps() {
        local path
        for path in "''${kept[@]}"; do
          if [[ $path == "$1" || $path == "$1"/* || $1 == "$path"/* ]]; then
            return 0
          fi
        done
        return 1
      }
      unkept=()
      shopt -s nullglob dotglob
      for entry in "$root"/home/*/* "$root"/var/lib/* "$root"/var/*; do
        below=/''${entry#"$root"/}
        case $below in
          /var/lib | /var/cache | /var/tmp | /var/lock | /var/run | /var/empty) continue ;;
        esac
        if keeps "$below"; then
          continue
        fi
        held=$(${pkgs.findutils}/bin/find "$entry" \( -type f -size +0 -o -type l ! -lname '/nix/store/*' \) -print -quit)
        if [[ -n $held ]]; then
          unkept+=("$below")
        fi
      done
      if ((''${#unkept[@]} > 0)); then
        printf '%s holds paths the system does not keep: %s; keep each in locket.persistence, or delete it from %s\n' \
          "$root" "''${unkept[*]}" "$root"
        exit 1
      fi
    '';
  };
}
