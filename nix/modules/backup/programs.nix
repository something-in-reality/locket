# The programs of a host's backup, which read what they save from /etc/locket (default.nix).
{
  config,
  lib,
  pkgs,
}:
let
  inherit (config.locket) storage;
  host = config.networking.hostName;
  state = config.services.locket.stateDirectory;

  runs = config.services.locket.enable && storage != null;
  # The storage's folder on the host, or null for a bucket.
  folder = if lib.hasPrefix "file://" storage then lib.removePrefix "file://" storage else null;

  # What `locketd` writes, by which the host reaches its backup: the password, and the key of a bucket.
  secrets = {
    password = "/run/secrets/storage/password";
  }
  // lib.optionalAttrs (folder == null) { key = "/run/secrets/storage/key.json"; };

  cache = "/var/cache/locket-backup";
  # The file that a new disk has (../image.nix).
  new = "/var/lib/locket-restore/new";

  # rustic's profile, to whose path rustic adds `.toml`; what is saved, a folder on each line; and what of that is on
  # a disk of its own.
  profile = "/etc/locket/backup";
  folders = "/etc/locket/backup.folders";
  apart = "/etc/locket/backup.apart";

  script =
    name: runtimeInputs: text:
    pkgs.writeShellApplication {
      inherit name text;
      runtimeInputs = runtimeInputs ++ [
        pkgs.coreutils
        pkgs.findutils
        pkgs.gnugrep
        pkgs.gnused
      ];
    };

  # rsync keeps no ACL on a Mac.
  acls = lib.optionalString pkgs.stdenv.hostPlatform.isLinux "--acls";

  # rustic with the host's repository.
  locket-backup = script "locket-backup" [ pkgs.rustic ] ''
    if [ "$(id -u)" != 0 ]; then
      echo "locket-backup: only root reads the backup's password" >&2
      exit 1
    fi
    exec rustic --use-profile ${profile} "$@"
  '';

  # Puts back a folder, or a file, as the newest snapshot has it. What the snapshot does not have stays, and in a
  # folder so does each link into the Nix store, as the configuration makes it. rustic writes through a link that
  # is in its way, so it restores to a new folder on the same disk, from which rsync links each file into place.
  # So a disk that gets full does so before anything is replaced. What is in the folder at each further path stays as
  # it is.
  locket-restore = script "locket-restore" [ locket-backup pkgs.rsync ] ''
    if [ $# = 0 ]; then
      echo "usage: locket-restore <folder> [<snapshot> [<path that stays>...]]" >&2
      echo "'locket-backup snapshots' lists the snapshots; the newest is 'latest'" >&2
      exit 2
    fi
    path=$(realpath --no-symlinks "$1")
    name=$(basename "$path")
    mkdir --parents "$(dirname "$path")"
    cd "$(dirname "$path")"
    umask 077
    globs=()
    stays=()
    for stay in "''${@:3}"; do
      below=''${stay#"$path"/}
      if [ "$below" != "$stay" ]; then
        globs+=(--glob "!/$(printf %s "$below" | sed 's/[][*?{}\]/\\&/g')/**")
        stays+=("./$name/$below")
      fi
    done
    # The folder may be a mount point, from outside which nothing can be linked.
    if [ -d "$name" ] && [ ! -L "$name" ]; then disk=$path; else disk=$PWD; fi
    new=$disk/.locket-restore-$name
    trap 'rm -rf "$new"' EXIT
    rm -rf "$new"
    mkdir "$new"
    touch "$new/.nobackup"
    locket-backup restore "''${globs[@]}" "''${2:-latest}:$path" "$new/$name"
    # rustic sets no owner and no mode of the folder itself. One that is there keeps its own, and one that is gone
    # gets the owner of the folder that it is in, and is private.
    if [ -d "$new/$name" ] && [ ! -L "$new/$name" ]; then
      if [ "$disk" = "$path" ]; then
        rsync --archive --xattrs ${acls} --numeric-ids --exclude='*' "$path/" "$new/$name"
      else
        chown --reference=. "$new/$name"
      fi
    elif [ "$disk" = "$path" ]; then
      echo "locket-restore: $path is a folder, and in the backup it is none: move it away first" >&2
      exit 1
    fi
    # rsync takes a path with one of `*?[` as a pattern, in which a backslash makes the next character itself.
    {
      if [ -d "$name" ]; then find "./$name" -mindepth 1 -lname '/nix/store/*' -print0; fi
      if [ "''${#stays[@]}" != 0 ]; then printf '%s\0' "''${stays[@]}"; fi
    } |
      sed --null-data 's/^\.//; /[[*?]/ s/[][*?\\]/\\&/g' |
      rsync --archive --hard-links --xattrs ${acls} --numeric-ids --checksum --force \
        --link-dest="$new" --from0 --exclude-from=- "$new/$name" .
  '';

  # Saves the host. Its last line is the backup as JSON, which the component of the host's system reads from
  # the output that the host keeps, and publishes as `locket.backup.v2`.
  save = script "locket-backup-save" [ locket-backup pkgs.jq ] ''
    folders=()
    while read -r folder; do
      if [ -e "$folder" ]; then folders+=("$folder"); fi
    done < ${folders}
    # 3: the snapshot is made, without a file that was gone before it was read.
    saved=$(locket-backup backup --json "''${folders[@]}") || [ $? = 3 ]
    locket-backup forget
    size=$(locket-backup repoinfo --json --only-files)
    jq --compact-output --null-input --arg host ${host} --argjson saved "$saved" --argjson size "$size" '{
      $host,
      time: (now * 1000 | floor),
      files: $saved.summary.total_files_processed,
      bytes: $saved.summary.total_bytes_processed,
      added: $saved.summary.data_added_packed,
      size: ([$size.files.repo[].size] | add)
    }'
  '';

  # Deletes what no snapshot has any more, and reads a twelfth of the rest. It exits with 2 where that is damaged.
  check = script "locket-backup-check" [ locket-backup ] ''
    locket-backup prune
    locket-backup check --read-data --read-data-subset=8% || exit 2
  '';

  # Restores the folders of a host that has the file `new`, which it then deletes. It waits until `locketd` has
  # written what reaches the backup, as it does once the host has its credential, or until a person deletes the file.
  # It exits with 2 where the storage answers and they cannot be restored. A storage without a repository gets it
  # here, with no snapshot. A folder on a disk of its own is no part of the disk that is new, and stays as it is.
  restore = script "locket-restore-host" [ locket-backup locket-restore pkgs.jq pkgs.systemd ] ''
    cd "$RUNTIME_DIRECTORY"

    mapfile -t left < ${apart}
    is_apart() {
      for disk in "''${left[@]}"; do
        if [[ "$1/" == "$disk/"* ]]; then return; fi
      done
      return 1
    }

    restored() {
      if is_apart "$1"; then return; fi
      echo "restoring $1"
      for _ in 1 2 3; do
        if locket-restore "$1" latest "''${left[@]}" < /dev/null; then return; fi
        locket-backup snapshots > /dev/null
      done
      echo "The backup of $1 cannot be restored. To start without the rest: rm ${new}, and restart the host"
      exit 2
    }

    echo "This host waits for ${storage}, which may have a backup of it. Until that answers, no service"
    echo "starts that has a state, and nobody but root logs in. To start without the backup: rm ${new}"
    secrets=(${lib.escapeShellArgs (lib.attrValues secrets)})
    for secret in "''${secrets[@]}"; do
      until [ -e "$secret" ]; do
        if [ ! -e ${new} ]; then exit; fi
        sleep 2
      done
    done

    if ! locket-backup snapshots --json > found; then
      if ! locket-backup init > /dev/null 2>&1; then exit 1; fi
      echo '[]' > found
    fi
    if [ "$(jq length found)" != 0 ]; then
      if [ "''${#left[@]}" != 0 ]; then
        echo "On disks of their own, which stay as they are: ''${left[*]}. Where such a disk is lost too: locket-restore <folder>"
      fi
      locket-backup ls latest > tree
      while read -r folder; do
        if [ "$folder" != ${lib.escapeShellArg state} ] &&
          grep --fixed-strings --line-regexp --quiet -- "''${folder#/}" tree; then
          restored "$folder"
        fi
      done < ${folders}
      # The components of the apps run already, each with an empty folder.
      trap 'systemctl start --no-block locket' EXIT
      systemctl stop locket
      while read -r folder; do
        if ! is_apart "/$folder"; then rm -rf --one-file-system "/''${folder:?}"; fi
        restored "/$folder"
      done < <(grep --extended-regexp --line-regexp -- '${lib.removePrefix "/" state}/[^/]+' tree)
    else
      echo "No backup of this host in ${storage}, so it begins empty"
    fi
    rm --force ${new}
  '';
in
{
  inherit
    cache
    check
    folder
    folders
    locket-backup
    locket-restore
    new
    profile
    restore
    runs
    save
    secrets
    ;
}
