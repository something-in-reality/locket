# The backup of a host, by rustic: each hour the folders of `locket.kept`, encrypted with a password derived
# from the locket's key, to the folder `backup/<host>/` of the locket's storage. A bucket has the backup
# of each host, and a folder that of its own host, the database's, alone.
#
# `locket-backup` is rustic with the host's repository, and `locket-restore` puts back a folder
# (programs.nix). nixos.nix and darwin.nix run them; a new NixOS host restores its own folders at its first
# boot, before what uses them.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  programs = import ./programs.nix { inherit config lib pkgs; };
  inherit (config.locket) kept storage;
  host = config.networking.hostName;

  # `path` as a glob in which `*` alone is any text.
  glob = lib.escape [
    "\\"
    "?"
    "["
    "]"
    "{"
    "}"
  ];
  # The key of the locket, that of the host, and what is opened with them, are in no backup, whatever a
  # module keeps.
  excluded = map glob (kept.excluded ++ [ config.services.locket.credential ]) ++ [
    "/run/secrets"
    "**/.config/locket"
  ];

  profile = (pkgs.formats.toml { }).generate "backup.toml" {
    global = {
      no-progress = true;
    }
    // lib.optionalAttrs (programs.secrets ? key) {
      env.GOOGLE_APPLICATION_CREDENTIALS = programs.secrets.key;
    };
    repository = {
      password-file = programs.secrets.password;
      cache-dir = programs.cache;
    }
    // (
      if programs.folder != null then
        { repository = "${programs.folder}/backup/${host}"; }
      else
        {
          repository = "opendal:gcs";
          options = {
            bucket = lib.removePrefix "gs://" storage;
            root = "/backup/${host}/";
          };
        }
    );
    backup = {
      init = true;
      inherit host;
      group-by = "host";
      # rustic matches what is in a folder that it saves, and not that folder.
      globs = lib.concatMap (path: [
        "!${path}"
        "!${path}/**"
      ]) excluded;
      exclude-if-present = [
        ".nobackup"
        "CACHEDIR.TAG"
      ];
    };
    forget = {
      group-by = "host";
      keep-hourly = 48;
      keep-daily = 14;
      keep-weekly = 4;
      keep-monthly = 6;
    };
  };
in
{
  options.locket.storage = lib.mkOption {
    type = lib.types.nullOr lib.types.str;
    default = null;
    description = "The address of the storage that has the host's backup, as the locket's file's `storage` configures it; null on a host that has none, as the storage is a folder of another.";
  };

  config = lib.mkIf programs.runs {
    locket.state = map (folder: "!${folder}") (
      [ programs.cache ] ++ lib.optional (programs.folder != null) programs.folder
    );
    locket.kept = {
      mounted = [ config.services.locket.stateDirectory ];
      # What locket's own components make again, or have keys in.
      excluded = map (component: "${config.services.locket.stateDirectory}/${component}") [
        "kernel"
        "nix-darwin"
        "nixos"
        "proxy"
      ];
    };
    environment.etc = {
      "locket/backup.toml".source = profile;
      "locket/backup.folders".text = lib.concatLines (lib.subtractLists kept.excluded kept.mounted);
      "locket/backup.apart".text = lib.concatLines (
        lib.filter (
          path: !lib.any (folder: path == folder || lib.hasPrefix "${folder}/" path) kept.excluded
        ) kept.apart
      );
    };
    environment.systemPackages = [
      programs.locket-backup
      programs.locket-restore
    ];
  };
}
