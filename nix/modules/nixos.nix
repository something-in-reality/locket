# A NixOS host's kernel: `locket-kernel`, the host's one locket process, a systemd service started
# at boot and restarted whenever it exits, on the disk disk.nix lays out, keeping what
# persistence.nix states. Its state directory holds the kernel's
# declaration and store and each component's state, and persists as cache, so a host starts without
# the log. Each file it creates is root's alone.
#
# It runs as root: the `nixos` component switches the host's system through `proc`, by `nix`,
# `nix-env`, `readlink`, `systemctl`, `systemd-run`, `journalctl` and `systemd-bless-boot`, each
# from the service's PATH. It compares the bootspec and the fstab of the system the host runs with
# the next one's to decide whether a switch reboots.
#
# locket-credential.service places the host's credential at /boot/locket.
#
# A counted boot (disk.nix) is confirmed by the `nixos` component, which starts
# locket-confirmed.service once the log has acknowledged the host running the system it booted.
# locket-boot-check.service, which boot-complete.target requires, waits for it on a counted boot
# not yet marked good; unconfirmed within the trial's period it fails, and the host reboots, so
# systemd-boot falls back to the entry before.
#
# /run/secrets, on the memory filesystem /run, root's and listed by root alone, is the directory
# the `secrets` component writes the host's opened settings into (secrets.nix). A service of
# `locket.secrets.services` reads each of its files as a credential of the file's name
# (`LoadCredential=`) and starts once each is written (`ConditionPathExists=`); the path unit
# `locket-secrets-<unit>` acts on it each time one is written, through `locket-restart@<unit>`
# where multi-user.target wants the unit, which starts it where its condition skipped it and
# restarts it with the new value otherwise, and through `locket-try-restart@<unit>` where nothing
# wants it at boot, which restarts it only while it runs, so a write never runs a timer's oneshot.
# `secrets` writes a file only where its content changes. Each user's directory /run/secrets/<user>
# is root's, and its default ACL, which tmpfiles sets, gives the user each file written there to
# read.
#
# Each user's managed files are hjem's: a file of the user's home that lib.outputs places. A
# managed file replaces a file already at its path. hjem's manifest of the files it placed,
# /var/lib/hjem, is kept across boots as the host's own state, cache, which a created host makes
# anew; kept, it lets hjem remove a file a later system no longer places.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  directory = "/run/secrets";

  # The files `names` of the directory of sealed files.
  files = map (name: "${directory}/${name}");

  # The names each unit reads, by unit.
  readers = lib.filterAttrs (_: names: names != [ ]) (
    lib.mapAttrs (_: lib.attrNames) config.locket.secrets.services
  );

  # The host's people, each a normal user (secrets.nix).
  people = lib.attrNames config.locket.requirements.secrets.users;

  # The verb of systemctl that acts on the unit `unit` when a file it reads is written: `restart`
  # where multi-user.target wants it, `try-restart` otherwise.
  verb =
    unit:
    if lib.elem "multi-user.target" config.systemd.services.${unit}.wantedBy then
      "restart"
    else
      "try-restart";

  # The units that read sealed files: each its credentials and the path unit that restarts it.
  readersModule = {
    systemd.services =
      lib.mapAttrs (_: names: {
        serviceConfig.LoadCredential = map (name: "${name}:${directory}/${name}") names;
        unitConfig.ConditionPathExists = files names;
      }) readers
      // lib.genAttrs [ "locket-restart@" "locket-try-restart@" ] (
        unit:
        let
          action = lib.removeSuffix "@" (lib.removePrefix "locket-" unit);
        in
        {
          description = "${action} of %i for a secret it reads";
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${config.systemd.package}/bin/systemctl ${action} %i.service";
          };
        }
      );

    systemd.paths = lib.mapAttrs' (
      unit: names:
      lib.nameValuePair "locket-secrets-${unit}" {
        wantedBy = [ "paths.target" ];
        pathConfig = {
          PathChanged = files names;
          Unit = "locket-${verb unit}@${unit}.service";
        };
      }
    ) readers;
  };

  # The trial's period in seconds, the `nixos` component's setting: the longest a counted boot
  # waits for its confirmation.
  period = (lib.importTOML ../../components/nixos/component.toml).settings.period;

  # systemd-bless-boot, which systemd keeps below lib/systemd, as a program of a PATH.
  bless = pkgs.linkFarm "systemd-bless-boot" [
    {
      name = "bin/systemd-bless-boot";
      path = "${config.systemd.package}/lib/systemd/systemd-bless-boot";
    }
  ];
in
{
  imports = [
    ./common.nix
    (import ./disk.nix { inherit self; })
    ./persistence.nix
    (import ./relay.nix { inherit self; })
    ./sshd.nix
    self.inputs.hjem.nixosModules.default
    readersModule
  ];

  systemd.services.locket = {
    description = "locket kernel";
    wantedBy = [ "multi-user.target" ];
    # It starts once the network is online, so its first connection has an address and a route.
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    # A switch that changes the unit restarts it in place.
    stopIfChanged = false;
    # nix and nix-env, and systemd-bless-boot; systemd's programs and coreutils are on every
    # unit's PATH.
    path = [
      config.nix.package
      bless
    ];
    startLimitIntervalSec = 0;
    serviceConfig = {
      # The kernel tells systemd once it serves, so a start or a restart within an activation
      # succeeds only where the kernel started.
      Type = "notify";
      ExecStart = lib.concatStringsSep " " [
        (lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.kernel)
        "--credential %d/locket"
        "--state %S/locket"
        "--port ${toString config.locket.port}"
      ];
      LoadCredential = "locket:/boot/locket";
      # A user's sshd reads the authorized key under the state directory, so every user passes
      # through it; what the kernel writes there is its own alone.
      StateDirectory = "locket";
      StateDirectoryMode = "0711";
      UMask = "0077";
      # The files `log` and `blob` hold open are the kernel's; this is systemd's own hard limit.
      LimitNOFILE = 524288;
      # Its diagnostics reach the machine's console beside the journal, where a host that never
      # receives its declaration is read.
      StandardOutput = "journal+console";
      StandardError = "journal+console";
      Restart = "always";
      RestartSec = "5s";
    };
  };

  # The host's own firewall admits its endpoint's port, so a peer reaches the endpoint directly
  # wherever the network before the host admits it, and each port its vendor's firewall admits.
  networking.firewall = {
    allowedTCPPorts = config.locket.requirements.firewall.tcp;
    allowedUDPPorts = [ config.locket.port ] ++ config.locket.requirements.firewall.udp;
  };

  locket.persistence = {
    directories = lib.optional (people != [ ]) "/var/lib/hjem";
    cache = [ "/var/lib/locket" ] ++ lib.optional (people != [ ]) "/var/lib/hjem";
  };

  hjem.clobberByDefault = true;

  systemd.tmpfiles.settings.locket."/run/secrets".d = {
    mode = "0711";
    user = "root";
    group = "root";
  };

  # Each user's directory, root's, which the user lists, and whose default ACL gives the user
  # each file written there to read. The ACL states its mask: tmpfiles sets the directory's mode
  # again at each run, which sets the mask to the mode's group bits, none.
  systemd.tmpfiles.settings.locket-secrets =
    lib.genAttrs (map (user: "${directory}/${user}") people)
      (
        path:
        let
          user = lib.removePrefix "${directory}/" path;
        in
        {
          d = {
            mode = "0700";
            user = "root";
            group = "root";
          };
          "a+".argument = "u:${user}:rx,m::rx,d:u:${user}:r,d:m::r";
        }
      );

  # Started by the `nixos` component to confirm a counted boot; it stays active for the boot.
  systemd.services.locket-confirmed = {
    description = "locket's confirmation of this boot";
    restartIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${pkgs.coreutils}/bin/true";
    };
  };

  # The check a counted boot passes before boot-complete.target, after which systemd blesses the
  # boot: on a boot that is counted and not yet marked, it waits for locket-confirmed.service; on
  # any other it passes at once. Unconfirmed within the trial's period, it fails, and the host
  # reboots.
  systemd.services.locket-boot-check = {
    description = "locket's confirmation of a counted boot";
    requiredBy = [ "boot-complete.target" ];
    before = [ "boot-complete.target" ];
    restartIfChanged = false;
    unitConfig.FailureAction = "reboot";
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      TimeoutStartSec = period;
    };
    path = [
      config.systemd.package
      bless
    ];
    script = ''
      [ "$(systemd-bless-boot status)" = indeterminate ] || exit 0
      until systemctl is-active --quiet locket-confirmed.service; do sleep 5; done
    '';
  };

  # The host's credential where the disk it booted carries none at /boot/locket: taken from the
  # file `locket` of the FAT volume labelled `locket`, a second disk of a Compute Engine instance
  # or a USB stick on a machine of its own, written to /boot/locket, and overwritten and removed
  # from the volume. It waits for the volume only while /boot/locket is absent; at every boot it
  # removes from a volume present the copy of the credential /boot/locket holds, which a boot that
  # ended between the two steps left there.
  systemd.services.locket-credential = {
    description = "locket's credential from the volume labelled locket";
    wantedBy = [ "locket.service" ];
    before = [ "locket.service" ];
    requires = [ "boot.mount" ];
    after = [ "boot.mount" ];
    restartIfChanged = false;
    path = [
      config.systemd.package
      pkgs.util-linux
      pkgs.coreutils
      pkgs.diffutils
    ];
    serviceConfig = {
      Type = "oneshot";
      PrivateTmp = true;
    };
    script = ''
      volume=/dev/disk/by-label/locket
      if [ ! -e /boot/locket ]; then
        udevadm wait --timeout=120 "$volume"
      elif [ ! -e "$volume" ]; then
        exit 0
      fi
      mkdir /tmp/volume
      mount -t vfat -o umask=0077 "$volume" /tmp/volume
      if [ ! -e /boot/locket ]; then
        cp /tmp/volume/locket /boot/locket.new
        sync /boot/locket.new
        mv /boot/locket.new /boot/locket
        sync /boot
      fi
      if cmp -s /tmp/volume/locket /boot/locket; then
        shred --remove /tmp/volume/locket
      fi
      umount /tmp/volume
    '';
  };
}
