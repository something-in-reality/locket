# The backup of a NixOS host: `locket-backup.service` each hour, `locket-backup-check.service` each week, and
# `locket-restore.service` on a host with a new disk, before any service that keeps a state. Such a disk has the
# file `new`: the image has it, and a person who installs a machine creates it. Without the file nothing is
# restored, so no state that is in use is written over.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  programs = import ./programs.nix { inherit config lib pkgs; };

  # What starts before the storage can be reached, by the targets that it is part of.
  early = [
    "basic.target"
    "nss-lookup.target"
    "sysinit.target"
    "time-sync.target"
  ];
  isEarly =
    service:
    lib.any (target: lib.elem target early || lib.hasPrefix "network" target) (
      service.before ++ service.wantedBy ++ service.requiredBy
    );
  # Each service with a state that a new host restores first.
  stateful = lib.filterAttrs (
    name: service:
    !lib.elem name [
      "locket"
      "locket-restore"
      "NetworkManager"
    ]
    && service.enable
    && service.serviceConfig ? StateDirectory
    && !isEarly service
  ) config.systemd.services;

  # A service that fails starts again: after a start of the host, a backup is made once the component of the host's
  # system has written its files, and the storage may be away. Whoever asked for the service, and each that requires
  # it, waits meanwhile.
  # By 2 a program says that the backup is damaged, which no other start mends.
  again = {
    Restart = "on-failure";
    RestartMode = "direct";
    RestartSec = "30s";
    RestartPreventExitStatus = 2;
  };

  run = description: program: {
    inherit description;
    wants = [ "network-online.target" ];
    after = [
      "locket-restore.service"
      "network-online.target"
    ];
    requires = [ "locket-restore.service" ];
    restartIfChanged = false;
    # It fails for good after ten starts, before the timer's next.
    startLimitBurst = 10;
    startLimitIntervalSec = 50 * 60;
    serviceConfig = again // {
      Type = "oneshot";
      ExecStart = lib.getExe program;
      CacheDirectory = baseNameOf programs.cache;
      CacheDirectoryMode = "0700";
      ReadWritePaths = lib.optional (programs.folder != null) programs.folder;
      Nice = 19;
      CPUSchedulingPolicy = "idle";
      IOSchedulingClass = "idle";
      CapabilityBoundingSet = [ "CAP_DAC_READ_SEARCH" ];
      UMask = "0077";
      NoNewPrivileges = true;
      LockPersonality = true;
      RestrictRealtime = true;
      RestrictSUIDSGID = true;
      RestrictNamespaces = true;
      PrivateDevices = true;
      ProtectClock = true;
      ProtectHostname = true;
      ProtectControlGroups = true;
      ProtectKernelLogs = true;
      ProtectKernelModules = true;
      ProtectKernelTunables = true;
      ProtectProc = "invisible";
      ProcSubset = "pid";
      ProtectHome = "read-only";
      ProtectSystem = "strict";
      RestrictAddressFamilies = [
        "AF_UNIX"
        "AF_INET"
        "AF_INET6"
      ];
      SystemCallArchitectures = "native";
      SystemCallFilter = [
        "@system-service"
        "~@privileged"
      ];
      SystemCallErrorNumber = "EPERM";
    };
  };

  timer = OnCalendar: {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      inherit OnCalendar;
      Persistent = true;
      RandomizedDelaySec = "5m";
    };
  };
in
{
  imports = [ ./. ];

  config = lib.mkIf programs.runs {
    locket.kept.excluded = [ "/var/lib/locket-restore" ];

    systemd.services = {
      # The database opens the storage's folder, which a switch may have to mount first.
      locket.unitConfig.RequiresMountsFor = lib.optional (programs.folder != null) programs.folder;
      locket-backup = run "backup of the host" programs.save;
      locket-backup-check = run "check of the host's backup" programs.check;
      locket-restore = {
        description = "restore of a new host from its backup";
        wantedBy = [ "multi-user.target" ];
        requiredBy = map (name: "${name}.service") (lib.attrNames stateful);
        # hjem's links replace what the backup has at their paths.
        before = map (name: "${name}.service") (
          lib.attrNames stateful
          ++ [
            "hjem-prepare"
            "systemd-user-sessions"
          ]
        );
        restartIfChanged = false;
        startLimitIntervalSec = 0;
        serviceConfig = again // {
          Type = "oneshot";
          RemainAfterExit = true;
          # Unlike a condition of the unit, it is asked again at each start after a failure.
          ExecCondition = "${lib.getExe' pkgs.coreutils "test"} -e ${programs.new}";
          ExecStart = lib.getExe programs.restore;
          StateDirectory = "locket-restore";
          RuntimeDirectory = "locket-restore";
          CacheDirectory = baseNameOf programs.cache;
          CacheDirectoryMode = "0700";
          UMask = "0077";
          # A host that nobody can log in to yet is read on its console.
          StandardOutput = "journal+console";
          StandardError = "journal+console";
        };
      };
    };
    systemd.timers = {
      locket-backup = timer "hourly";
      locket-backup-check = timer "weekly";
    };
  };
}
