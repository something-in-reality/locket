# locket.persistence: what a NixOS host keeps, one statement that each consumer reads. The root is
# tmpfs and starts empty at each boot; impermanence's `environment.persistence."/pool"` binds each
# kept path from the same path under /pool, and a backup copies the kept paths off the host. Its
# shape is impermanence's without the root: system `directories` and `files`, and
# `users.<name>.directories` and `files` relative to the user's home; `exclude`, at either level,
# are globs of paths under those that stay on the host and are never copied off it; `mounted` are
# absolute paths other filesystems hold, at or below which nothing is kept. Definitions from
# several modules merge.
#
# Kept and excluded on every host: the host's own state, which a rebuilt host makes anew and which
# holds its identity: the users' and groups' ids, systemd's timers and random seed, the journal,
# hjem's manifest, locket's state directory, and each user's ~/.config/locket, which holds the
# user's key. Kept on a host's system: each systemd unit's StateDirectory=, under /var/lib/private
# for a unit of DynamicUser=. The base system, which composes no host, keeps the host's own state
# alone, so no system a host switches to from it finds on /pool a service's state it does not keep.
# /nix, /boot, which holds the host's seed, and /etc/machine-id are filesystem.nix's
# own mounts, outside the statement.
#
# configuration.json holds `persistence`, the root and every kept path, absolute, which the host's
# switch checks the root against; and `mounts`, each filesystem of the fstab by its mount point,
# which the switch compares to decide whether it reboots.
{ config, lib, ... }:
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

  exclude =
    relative:
    mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "**/target" ];
      description = "Globs of paths ${relative} that stay on the host and are never copied off it: what a rebuilt host makes anew, is rebuilt from source or is fetched again.";
    };

  # The host's own state, kept across boots and never copied off the host.
  state = [
    "/var/lib/nixos"
    "/var/lib/systemd"
    "/var/log"
    "/var/lib/hjem"
    "/var/lib/locket"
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

  # The users whose homes hold a ~/.config/locket.
  normal = lib.filterAttrs (_: user: user.isNormalUser) config.users.users;
  # Whether `path`, absolute, is the root filesystem's: at or below no mounted path.
  own = path: !lib.any (mounted: path == mounted || lib.hasPrefix "${mounted}/" path) cfg.mounted;

  # Each directory kept, but one below another kept directory, which the other's bind holds.
  directories = lib.filter (
    path: own path && !lib.any (other: lib.hasPrefix "${other}/" path) cfg.directories
  ) (lib.unique cfg.directories);

  files = lib.filter own (lib.unique cfg.files);

  # What the host keeps of each user's home, each path relative to it.
  users = lib.mapAttrs (
    name: user:
    let
      home = path: own "${config.users.users.${name}.home}/${path}";
    in
    {
      directories = lib.filter home (lib.unique user.directories);
      files = lib.filter home (lib.unique user.files);
    }
  ) cfg.users;

  # Every kept path, absolute.
  kept =
    directories
    ++ files
    ++ lib.concatLists (
      lib.mapAttrsToList (
        name: user:
        map (path: "${config.users.users.${name}.home}/${path}") (user.directories ++ user.files)
      ) users
    );

in
{
  options.locket.persistence = {
    directories = paths "directories, as absolute paths," [ "/var/lib/stalwart-mail" ];
    files = paths "files, as absolute paths," [ "/etc/adjtime" ];
    exclude = exclude "under `directories` and `files`, absolute";
    mounted = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "/home/alice/code" ];
      description = "Absolute paths another filesystem holds: no directory or file at or below one is kept, the users' included.";
    };
    users = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            directories = paths "directories, relative to the user's home," [ "notes" ];
            files = paths "files, relative to the user's home," [ ".gitconfig" ];
            exclude = exclude "under the user's `directories` and `files`, relative to the user's home";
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
      description = "The persistent root, which holds each kept path at the same path below it.";
    };
    kept = mkOption {
      type = types.listOf types.str;
      readOnly = true;
      default = kept;
      description = "Every path the host keeps, absolute, the users' below their homes.";
    };
  };

  config = {
    locket.persistence = {
      directories = state ++ lib.optionals (config.locket.name != null) stateDirectories;
      exclude = state;
      users = lib.mapAttrs (_: _: {
        directories = [ ".config/locket" ];
        exclude = [ ".config/locket" ];
      }) normal;
    };

    environment.persistence.${cfg.root} = {
      hideMounts = true;
      inherit directories files users;
    };
    locket.configuration = {
      persistence = { inherit (cfg) root kept; };
      mounts = lib.mapAttrs' (
        _: fs:
        lib.nameValuePair fs.mountPoint {
          what = toString fs.device;
          type = fs.fsType;
          options = lib.concatStringsSep "," fs.options;
        }
      ) config.fileSystems;
    };
  };
}
