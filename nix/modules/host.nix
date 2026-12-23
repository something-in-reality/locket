# The profile of a NixOS host of a locket, `nixosModules.host`: its disk, boot, and what persists.
# It imports the kernel's service, `nixosModules.locket`, and impermanence, and enables neither:
# lib.outputs and image.nix set `services.locket.enable`.
#
# The root is tmpfs, so each boot starts it empty. The disk holds two partitions, found by label:
# the ESP, mounted at /boot, and `persist`, mounted at /persist. /nix and /etc/machine-id bind from
# the same paths under /persist, and impermanence binds each path that is kept: what a tmpfs root needs
# (users' and groups' ids, systemd's state, the journal), the `StateDirectory` of each service, the
# folders of `locket.state`, the kernel's cache where the service is enabled, hjem's manifest where the
# host has a user, and so hjem (nix/locket.nix); and each user's ~/.cache, and /tmp, emptied at each boot. A
# host's credential is on the ESP (nixos.nix).
#
# A switch is refused while /persist holds data no kept path holds, as a system that stops
# keeping a path leaves it there (`system.preSwitchChecks.locket-persistence`).
#
# The disk is image.nix's image, written to a disk of any size: at boot the initrd's
# systemd-repart grows `persist` into the space after it, and its filesystem grows to fill it.
# UEFI firmware loads systemd-boot from the ESP's fallback path, so the disk alone decides what
# boots. Each entry a switch installs is counted for one boot, blessed once the boot reaches
# boot-complete.target (nixos.nix), and passed over for the entry before where it does not.
{ self }:
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  persist = "/persist";
  persisted = config.environment.persistence.${persist};

  # The home of each person who uses the host.
  homes = lib.mapAttrs (_: user: user.home) (
    lib.filterAttrs (_: user: user.isNormalUser) config.users.users
  );
  isIn = home: lib.hasPrefix "${home}/";

  # Every path kept, absolute.
  kept =
    map (directory: directory.dirPath) persisted.directories
    ++ map (file: file.filePath) persisted.files
    ++ lib.concatMap (
      user: map (directory: directory.dirPath) user.directories ++ map (file: file.filePath) user.files
    ) (lib.attrValues persisted.users);
in
{
  imports = [
    self.nixosModules.locket
    self.inputs.impermanence.nixosModules.default
  ];

  fileSystems = {
    "/" = {
      device = "none";
      fsType = "tmpfs";
      options = [ "mode=0755" ];
    };
    # Readable by root alone.
    "/boot" = {
      device = "/dev/disk/by-partlabel/esp";
      fsType = "vfat";
      options = [ "umask=0077" ];
    };
    ${persist} = {
      device = "/dev/disk/by-partlabel/persist";
      fsType = "ext4";
      options = [ "noatime" ];
      neededForBoot = true;
      autoResize = true;
    };
    "/nix" = {
      device = "${persist}/nix";
      fsType = "none";
      options = [ "bind" ];
    };
    # In place before systemd starts, which reads the machine id first and writes it on first
    # boot.
    "/etc/machine-id" = {
      device = "${persist}/etc/machine-id";
      fsType = "none";
      options = [ "bind" ];
      neededForBoot = true;
    };
  };

  # systemd writes the machine id straight into the bound file; systemd-machine-id-commit would
  # start on every boot for the bind's mount point.
  systemd.suppressedSystemUnits = [ "systemd-machine-id-commit.service" ];

  environment.persistence.${persist} = {
    hideMounts = true;
    directories = lib.unique (
      [
        "/var/lib/nixos"
        "/var/lib/systemd"
        "/var/log"
        # What a program writes to /tmp, as nix writes each NAR it exports, is not held in memory.
        {
          directory = "/tmp";
          mode = "1777";
        }
      ]
      ++ map (
        directory:
        if directory == "/var/lib/private" then
          {
            inherit directory;
            mode = "0700";
          }
        else
          directory
      ) (lib.filter (path: !lib.any (home: isIn home path) (lib.attrValues homes)) config.locket.kept)
      ++ lib.optional config.services.locket.enable "/var/cache/${config.systemd.services.locket.serviceConfig.CacheDirectory}"
      ++ lib.optional (config ? hjem) "/var/lib/hjem"
    );
    users = lib.mapAttrs (_: home: {
      directories = [
        ".cache"
      ]
      ++ map (lib.removePrefix "${home}/") (lib.filter (isIn home) config.locket.kept);
    }) homes;
  };
  boot.tmp.cleanOnBoot = true;

  # The refusal of a system whose /persist holds data it does not keep, which
  # `switch-to-configuration` runs before it switches: each entry of each home, of /var/lib, and of
  # /var but lib and what holds no state, that no kept path is or holds, where it holds a file that
  # is not empty, or a link but one into the store, anywhere in its tree.
  system.preSwitchChecks.locket-persistence = ''
    root=${persist}
    kept=(${lib.escapeShellArgs kept})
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
      printf '%s holds paths the system does not keep: %s; keep each in locket.state, or delete it from %s\n' \
        "$root" "''${unkept[*]}" "$root"
      exit 1
    fi
  '';

  # repart resolves the ESP's partition to the disk holding it, and grows `persist` beneath its
  # mounted filesystem, as it grows a mounted root.
  boot.initrd.systemd.repart = {
    enable = true;
    device = "/dev/disk/by-partlabel/esp";
  };
  boot.initrd.systemd.services.systemd-repart.after = [
    "${utils.escapeSystemdPath "/sysroot${persist}"}.mount"
  ];
  # The partition `persist`, last on the disk, so it grows into the space after it.
  systemd.repart.partitions."20-persist" = {
    Type = "linux-generic";
    Label = "persist";
    Format = "ext4";
  };

  boot.loader.systemd-boot = {
    enable = true;
    bootCounting = {
      enable = true;
      tries = 1;
    };
    # The 1 GiB ESP holds Linux and the initrd of each generation it lists.
    configurationLimit = lib.mkDefault 4;
  };
  boot.loader.efi.canTouchEfiVariables = false;

  # The kernel's consoles, the last present being /dev/console; the reboot 10 s after a panic; and
  # a panic when the initrd reaches emergency.target, so a boot that fails in the initrd reboots.
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=hvc0"
  ]
  ++ lib.optional pkgs.stdenv.hostPlatform.isAarch64 "console=ttyAMA0,115200"
  ++ [
    "panic=10"
    "boot.panic_on_fail"
  ];

  # The initrd's drivers for virtio disks, virtio SCSI disks and the virtio console.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
    "virtio_scsi"
  ];
}
