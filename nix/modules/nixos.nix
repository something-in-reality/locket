# A NixOS host's kernel: `locketd`, the host's one locket process, the systemd service `locket`,
# started at boot and restarted whenever it exits, on the disk disk.nix lays out. It runs as root:
# the `nixos` component switches the host's system through `proc` with nix, systemctl and
# systemd-bless-boot from the service's PATH. Each file it creates is root's alone; its state
# directory holds the kernel's declaration and store and each component's state.
#
# Its credential is systemd's credential `locket` (`ImportCredential=`): passed by a hypervisor in
# SMBIOS type 11, read by systemd-stub from the ESP's `loader/credentials/locket.cred`, or that
# file on a boot of a Type #1 entry, through /run/credstore. locket-credential.service writes the
# file from the volume labelled `locket` where the disk carries none.
#
# A counted boot (disk.nix) is confirmed by the `nixos` component, which starts
# locket-confirmed.service once the log has acknowledged the host running the system it booted.
# locket-boot-check.service, which boot-complete.target requires, waits for it on a counted boot
# not yet blessed; unconfirmed within the confirm timeout it fails, and the host reboots, so
# systemd-boot falls back to the entry before.
#
# The `secrets` component writes each file of `locket.secrets` at its path below /run/secrets,
# root's and listed by root alone; an owner's directory /run/secrets/<owner> carries a default ACL
# giving the owner each file written there to read. A unit that loads one of them by
# `LoadCredential=` starts once each is written (`ConditionPathExists=`), and the path unit
# `locket-secrets-<unit>` acts on it each time one changes: through `locket-restart@<unit>` where
# multi-user.target wants it, which starts it where its condition skipped it and restarts it
# otherwise, and through `locket-try-restart@<unit>` where nothing starts it at boot, which
# restarts it only while it runs.
#
# Each user's managed files are hjem's, which replace a file already at their paths.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  locket = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
  directory = "/run/secrets";
  paths = lib.mapAttrsToList (_: secret: secret.path) config.locket.secrets;
  owners = lib.unique (
    lib.filter (owner: owner != null) (
      lib.mapAttrsToList (_: secret: secret.owner) config.locket.secrets
    )
  );

  # The paths of `locket.secrets` the service `service` loads as credentials.
  reads =
    service:
    lib.filter (path: lib.elem path paths) (
      map (entry: lib.concatStringsSep ":" (lib.drop 1 (lib.splitString ":" entry))) (
        lib.toList (service.serviceConfig.LoadCredential or [ ])
      )
    );

  readers = lib.filterAttrs (_: service: reads service != [ ]) config.systemd.services;

  verb = service: if lib.elem "multi-user.target" service.wantedBy then "restart" else "try-restart";

  # The confirm timeout, the `nixos` component's setting: the longest a counted boot waits for its
  # confirmation.
  confirmTimeout = (lib.importTOML ../../components/nixos/component.toml).settings."confirm-timeout";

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
    (import ./relay.nix { inherit self; })
    self.inputs.hjem.nixosModules.default
  ];

  # Each service that loads a file of `locket.secrets` starts once each is written.
  options.systemd.services = lib.mkOption {
    type = lib.types.attrsOf (
      lib.types.submodule (
        { config, ... }:
        {
          unitConfig.ConditionPathExists = lib.mkIf (reads config != [ ]) (reads config);
        }
      )
    );
  };

  config = {
    systemd.services = {
      locket = {
        description = "locket kernel";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        # A switch that changes the unit restarts it in place.
        stopIfChanged = false;
        path = [
          config.nix.package
          bless
        ];
        startLimitIntervalSec = 0;
        serviceConfig = {
          # The kernel tells systemd once it serves, so a start within an activation succeeds only
          # where the kernel started.
          Type = "notify";
          ExecStart = lib.concatStringsSep " " [
            (lib.getExe' locket "locketd")
            "--credential %d/locket"
            "--state %S/locket"
            "--port ${toString config.locket.port}"
          ];
          ImportCredential = "locket";
          # A user's sshd reads the authorized key under the state directory, so every user passes
          # through it.
          StateDirectory = "locket";
          StateDirectoryMode = "0711";
          UMask = "0077";
          LimitNOFILE = 524288;
          # A host that never receives its declaration is read on its console.
          StandardOutput = "journal+console";
          StandardError = "journal+console";
          Restart = "always";
          RestartSec = "5s";
        };
      };

      # Started by the `nixos` component to confirm a counted boot; it stays active for the boot.
      locket-confirmed = {
        description = "locket's confirmation of this boot";
        restartIfChanged = false;
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${pkgs.coreutils}/bin/true";
        };
      };

      locket-boot-check = {
        description = "locket's confirmation of a counted boot";
        requiredBy = [ "boot-complete.target" ];
        before = [ "boot-complete.target" ];
        restartIfChanged = false;
        unitConfig.FailureAction = "reboot";
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          TimeoutStartSec = confirmTimeout;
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

      # The credential from the file `loader/credentials/locket.cred` of the volume labelled
      # `locket`, a second disk of a Compute Engine instance, where the ESP carries none: written
      # to the ESP, and removed from the volume.
      locket-credential = {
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
          credential=/boot/loader/credentials/locket.cred
          if [ ! -e $credential ]; then
            udevadm wait --timeout=120 "$volume"
          elif [ ! -e "$volume" ]; then
            exit 0
          fi
          mkdir /tmp/volume
          mount -t vfat -o umask=0077 "$volume" /tmp/volume
          if [ ! -e $credential ]; then
            mkdir -p /boot/loader/credentials
            cp /tmp/volume/loader/credentials/locket.cred $credential.new
            sync $credential.new
            mv $credential.new $credential
            sync /boot
          fi
          if cmp -s /tmp/volume/loader/credentials/locket.cred $credential; then
            shred --remove /tmp/volume/loader/credentials/locket.cred
          fi
          umount /tmp/volume
        '';
      };
    }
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
      unit: service:
      lib.nameValuePair "locket-secrets-${unit}" {
        wantedBy = [ "paths.target" ];
        pathConfig = {
          PathChanged = reads service;
          Unit = "locket-${verb service}@${unit}.service";
        };
      }
    ) readers;

    systemd.tmpfiles.settings.locket = {
      "/run/credstore".d.mode = "0700";
      "/run/credstore/locket"."L+".argument = "/boot/loader/credentials/locket.cred";
      ${directory}.d = {
        mode = "0711";
        user = "root";
        group = "root";
      };
    }
    # Each owner's directory, root's, which the owner lists, and whose default ACL gives the owner
    # each file written there to read. The ACL states its mask: tmpfiles sets the directory's mode
    # again at each run, which sets the mask to the mode's group bits, none.
    // lib.genAttrs (map (owner: "${directory}/${owner}") owners) (path: {
      d = {
        mode = "0700";
        user = "root";
        group = "root";
      };
      "a+".argument =
        let
          owner = lib.removePrefix "${directory}/" path;
        in
        "u:${owner}:rx,m::rx,d:u:${owner}:r,d:m::r";
    });

    # The host's own firewall admits its endpoint's port, so a peer reaches the endpoint directly
    # wherever the network before the host admits it.
    networking.firewall.allowedUDPPorts = [ config.locket.port ];

    hjem.clobberByDefault = true;

    # `ssh` runs `sshd -i` from locket's closure for each request: its privilege separation user,
    # and PAM's `sshd` service opening a logind session for each login.
    users.users.sshd = {
      isSystemUser = true;
      group = "sshd";
      description = "SSH privilege separation user";
    };
    users.groups.sshd = { };
    security.pam.services.sshd.startSession = true;
  };
}
