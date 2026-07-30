# The pool: the lock's layout mounted, a tmpfs root so a reboot is a
# reinstall, /nix and /persist bound out of the pool, and the derived
# persist set — belmont.persist, contributed by the module that owns each
# path, never declared by a host. Everything else starts empty.
#
# One carrier, so one pool: a machine whose disk palm writes and a machine
# stood up from an image palm uploaded mount the same layout the same way,
# and the boot module beside this one carries the whole of what differs.
#
# repart runs in the initrd on every boot with the same layout: it grows the
# pool into whatever disk the machine turns out to have, and on a disk whose
# image carried no pool at all — a host that converges from the log — it
# creates and formats one. The filesystem then grows to match at mount time
# (autoResize renders as x-systemd.growfs).
{
  impermanence,
  contract,
  layout,
}:
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  # The layout comes from the lock — the one copy image assembly also reads,
  # so the disk that was written and the disk being mounted cannot drift.
  byLabel =
    label:
    lib.findFirst (p: p.Label == label) (throw "the lock's layout carries no `${label}` partition") (
      lib.attrValues layout.partitions
    );
  device = label: "/dev/disk/by-partlabel/${(byLabel label).Label}";

  # Where the pool lands — protocol/pool.json's word, the same one the
  # daemon's genesis converge reads paths under.
  mount = contract.mount;

  # Where what survives a reboot lives, bound out of the pool: one name for
  # the mount, the persistence declaration and the initrd's own reads of it.
  persist = "/persist";

  # The disk repart operates on is the one the firmware loaded the UKI from:
  # systemd-stub publishes that partition in LoaderDevicePartUUID, and its
  # parent is the disk. repart's own discovery walks up from the root
  # filesystem instead, and this root is tmpfs — so the resolution is spelled
  # here, and a boot that cannot name its disk refuses rather than guesses.
  repartBootDisk = pkgs.writeShellScript "repart-the-boot-disk" ''
    set -eu
    PATH=/bin:/sbin
    udevadm settle
    var=/sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f
    if [ ! -r "$var" ]; then
      echo "belmont: no LoaderDevicePartUUID — the boot disk is unnamed, so none is repartitioned" >&2
      exit 1
    fi
    # efivarfs prefixes four attribute bytes; the value is UTF-16LE, so
    # for an ASCII UUID the same bytes with the NULs taken out. The
    # firmware spells it in capitals and udev in lower case.
    uuid=$(tail -c +5 "$var" | tr -d '\0' | tr '[:upper:]' '[:lower:]')
    part=$(readlink -f "/dev/disk/by-partuuid/$uuid")
    sys=$(readlink -f "/sys/class/block/''${part##*/}")
    if [ ! -e "$sys/partition" ]; then
      echo "belmont: booted from $part, which is a whole disk" >&2
      exit 1
    fi
    ${config.boot.initrd.systemd.package}/bin/systemd-repart \
      --definitions=/etc/repart.d --dry-run=no --empty=refuse --discard=yes \
      "/dev/$(basename "''${sys%/*}")"
    # repart's resize makes the kernel re-read the partition table, and a
    # mount racing that re-read is killed under it. This unit is done only
    # when udev has re-settled the disk, so Before= the pool mount holds.
    exec udevadm settle
  '';

  # What survives on any member, then what this system's modules declare.
  directories = [
    { directory = "/var/lib/nixos"; }
    { directory = "/var/lib/systemd"; }
    { directory = "/var/log"; }
  ]
  ++ map (p: {
    inherit (p)
      directory
      user
      group
      mode
      ;
  }) config.belmont.persist;

  # The binds impermanence lays in the initrd, for the persisted paths stage 2
  # is too late for (/var/lib/nixos among them — the uid/gid map the first
  # activation writes). Read back out of its own output, so this list is the
  # mounts themselves and not a second reading of which paths are needed for
  # boot.
  initrdBinds = lib.filter (
    m: lib.hasPrefix "/sysroot${persist}/" m.what
  ) config.boot.initrd.systemd.mounts;

  # Their sources, created before they mount: impermanence creates a bind's
  # source only where the systemd initrd is off, and this substrate runs it on,
  # so a fresh pool would meet every one of those mounts with nothing to bind
  # and lose the state to the tmpfs root, shadowed on the next boot.
  persistSources = pkgs.writeShellScript "belmont-persist-sources" ''
    set -eu
    PATH=/bin:/sbin
    mkdir -p ${lib.escapeShellArgs (map (m: m.what) initrdBinds)}
  '';
in
{
  imports = [ impermanence.nixosModules.impermanence ];

  fileSystems."/" = {
    device = "tmpfs";
    fsType = "tmpfs";
    options = [
      "defaults"
      "size=50%"
      "mode=0755"
    ];
  };

  fileSystems."/boot" = {
    device = device "esp";
    fsType = (byLabel "esp").Format;
    options = [ "umask=0077" ];
  };

  # The binds' source: stage 1 must mount the pool before anything bound
  # from it. autoResize because repart grows the partition and not the
  # filesystem in it.
  fileSystems.${mount} = {
    device = device "pool";
    fsType = (byLabel "pool").Format;
    neededForBoot = true;
    autoResize = true;
  };

  fileSystems."/nix" = {
    device = "${mount}/nix";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };
  fileSystems.${persist} = {
    device = "${mount}${persist}";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  # The layout, fed to repart as the repart.d sections it already is.
  boot.initrd.systemd.repart.enable = true;
  systemd.repart.partitions = layout.partitions;

  boot.initrd.systemd.services.systemd-repart = {
    wantedBy = [ "initrd-root-fs.target" ];
    # The partition must exist and be grown before the mount that uses it.
    before = [ "${utils.escapeSystemdPath "/sysroot${mount}"}.mount" ];
    serviceConfig.ExecStart = lib.mkForce [
      " "
      "${repartBootDisk}"
    ];
  };
  # The initrd ships only the binaries named here: the boot-disk resolution
  # above, growfs for the mount it makes room for, and the sources the persist
  # binds need to exist.
  boot.initrd.systemd.storePaths = [
    repartBootDisk
    persistSources
    "${config.boot.initrd.systemd.package}/lib/systemd/systemd-growfs"
  ];

  # The persist binds' sources, made on the pool itself: after the pool's own
  # bind carries /sysroot/persist, before each mount that reads a directory
  # under it, and required by the activation those mounts serve — so a pool
  # that cannot carry them refuses the boot instead of losing the state.
  boot.initrd.systemd.services."belmont-persist-sources" = {
    description = "belmont: make the persist binds' sources on the pool";
    enable = initrdBinds != [ ];
    unitConfig.DefaultDependencies = false;
    wantedBy = [ "initrd.target" ];
    requiredBy = [ "initrd-nixos-activation.service" ];
    requires = [ "${utils.escapeSystemdPath "/sysroot${persist}"}.mount" ];
    after = [ "${utils.escapeSystemdPath "/sysroot${persist}"}.mount" ];
    before = map (m: "${utils.escapeSystemdPath m.where}.mount") initrdBinds;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${persistSources}";
    };
  };

  # On this layout the store reaches /sysroot through the pool's binds,
  # well after the tmpfs root itself is up. initrd-parse-etc is the
  # synchronization point whose completion starts the cleanup/switch-root
  # chain, and that chain cancels whatever has not run yet — including
  # finding the NixOS closure, which must wait for the store. Holding
  # parse-etc until the closure is found keeps the whole handoff ordered.
  boot.initrd.systemd.services.initrd-parse-etc = {
    requires = [ "initrd-find-nixos-closure.service" ];
    after = [ "initrd-find-nixos-closure.service" ];
  };

  # The machine's own identity, and the host keys of an sshd that runs here:
  # a member without one is persisted no keys, so a later `ssh` selection
  # generates them instead of meeting four empty files that already exist.
  environment.persistence.${persist} = {
    hideMounts = true;
    inherit directories;
    files = [
      "/etc/machine-id"
    ]
    ++ lib.optionals config.services.openssh.enable [
      "/etc/ssh/ssh_host_ed25519_key"
      "/etc/ssh/ssh_host_ed25519_key.pub"
      "/etc/ssh/ssh_host_rsa_key"
      "/etc/ssh/ssh_host_rsa_key.pub"
    ];
  };
}
