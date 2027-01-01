# The file systems of a host whose disk has the partitions `esp` and `persist`, as that of the image. The root is empty at
# each start, and what is kept is mounted from its path in `/persist`.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  persist = "/persist";
  caches = map (user: "${config.users.users.${user}.home}/.cache") cfg.users;

  # The mounts of the initrd, which systemd and the activation need.
  early = [
    "/etc/machine-id"
    "/nix"
  ]
  ++ cfg.system;
  # The mounts after it, without those that are in another. `/tmp`, `/var/cache` and the caches are emptied at a start, and
  # `/var/lib/machines` has the disks of the guests.
  directories =
    let
      all = [
        "/tmp"
        "/var/cache"
        "/var/lib/machines"
      ]
      ++ caches
      ++ cfg.state;
    in
    lib.filter (it: !lib.any (other: lib.hasPrefix "${other}/" it) all) all;

  bind = path: {
    device = "${persist}${path}";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };
in
{
  imports = [ ./state.nix ];

  # The root key, which is not in the backup.
  services.locket.state = [ "~/.config/locket" ];

  fileSystems = {
    "/" = {
      device = "none";
      fsType = "tmpfs";
      options = [ "mode=0755" ];
    };
    "/boot" = {
      device = "/dev/disk/by-partlabel/esp";
      fsType = "vfat";
    };
    ${persist} = {
      device = "/dev/disk/by-partlabel/persist";
      fsType = "ext4";
      options = [ "noatime" ];
      autoResize = true;
      neededForBoot = true;
    };
  }
  // lib.genAttrs early bind;
  # systemd writes the machine ID into the mounted file.
  systemd.suppressedSystemUnits = [ "systemd-machine-id-commit.service" ];

  systemd.mounts = map (path: {
    what = "${persist}${path}";
    where = path;
    type = "none";
    options = "bind";
    requiredBy = [ "local-fs.target" ];
  }) directories;
  # A switch creates files by the rules of tmpfiles before it starts `local-fs.target`.
  systemd.services.systemd-tmpfiles-resetup.unitConfig.WantsMountsFor = directories;

  system.activationScripts.state = {
    deps = [
      "users"
      "groups"
    ];
    text = ''
      # Creates each directory as the owner of the one that it is in, and copies it to the disk if it is new there.
      for it in ${lib.escapeShellArgs directories}; do
        in=$it
        until [ -e "$in" ]; do in=$(dirname "$in"); done
        [ -e "$it" ] || setpriv --reuid="$(stat -c %u "$in")" --regid="$(stat -c %g "$in")" --clear-groups mkdir -p "$it"
        [ -e "${persist}$it" ] || cp --archive --parents "$it" ${persist}
      done
    '';
  };

  # Where they are on a disk whose partition `persist` was mounted at `/`.
  services.openssh.hostKeys = lib.mkDefault [
    {
      type = "ed25519";
      path = "${persist}/etc/ssh/ssh_host_ed25519_key";
    }
  ];

  boot.tmp.cleanOnBoot = true;
  systemd.tmpfiles.settings.locket = {
    "${persist}/var/lib/private".d.mode = "0700";
  }
  // lib.genAttrs ([ "/var/cache" ] ++ caches) (_: {
    # With `:`, a directory that exists keeps its owner and its mode.
    "D!" = {
      user = ":root";
      group = ":root";
      mode = ":0755";
    };
  });

  # r[state.kept]
  system.preSwitchChecks.state = ''
    persist=$(mktemp --directory)
    ${pkgs.util-linux}/bin/mount ${config.fileSystems.${persist}.device} "$persist"
    trap 'cd / && ${pkgs.util-linux}/bin/umount "$persist" && rmdir "$persist"' EXIT
    cd "$persist"
    files=$(${pkgs.findutils}/bin/find . \( ${
      lib.concatMapStringsSep " -o " (path: "-path ${lib.escapeShellArg ".${path}"}") (
        # What NixOS generates, and caches.
        [
          "/etc/.clean"
          "/etc/group*"
          "/etc/passwd*"
          "/etc/resolv.conf*"
          "/etc/shadow*"
          "/etc/ssh/ssh_host_*"
          "/etc/sub?id*"
          "/root/.nix-channels"
          "*/.cache"
          "*/.updated"
        ]
        ++ map (it: "/etc/${it.target}") (
          lib.filter (it: it.mode != "symlink") (lib.attrValues config.environment.etc)
        )
        ++ early
        ++ directories
      )
    } \) -prune -o -type f -size +0 -printf '/%P\n' | sed -n 1,20p)
    if [ -n "$files" ]; then
      echo "the disk has files that the system does not keep: add their directories to \`services.locket.state\`, or delete them"
      echo "$files"
      exit 1
    fi
  '';
  # Another layout is mounted by a reboot.
  system.switch.inhibitors.disk = persist;

  # The initrd grows `persist` to the end of the disk.
  boot.initrd.systemd.repart = {
    enable = true;
    device = "/dev/disk/by-partlabel/esp";
  };
  boot.initrd.systemd.services.systemd-repart.after = [ "sysroot-persist.mount" ];
  systemd.repart.partitions.persist = {
    Type = "linux-generic";
    Label = "persist";
  };
}
