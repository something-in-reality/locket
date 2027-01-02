# A NixOS host: the daemon `locket host`, its secrets, and how it switches to another system.
#
# This module and `locket` share:
#
# - `$CREDENTIALS_DIRECTORY/locket`: the credential of the host.
# - `locket host secrets <system>`: writes the secrets in `etc/locket/secrets.json` of the system to `/run/secrets`.
# - `locket-connected.service`, which runs `locket host watch <seconds>`: it ends when the host has been connected, and
#   fails if the host has to reboot. The unit of a switch starts it.
# - `$LOCKET_SSHD`: `sshd -i` serves each connection to this Unix socket, and accepts the keys in
#   `/run/locket/authorized_keys`, a file that the daemon writes, for every user.
# - `$LOCKET_PUBLIC`, if it is set: the daemon accepts connections from outside the locket, for the addresses of all apps.
# - `$LOCKET_PORT`, if it is set: the daemon receives connections at this UDP port, and publishes its public addresses.
{
  package,
  # Whether machines outside the locket can connect to the ports of HTTP, HTTPS and the relay.
  public,
  # The UDP port at which a machine at a cloud can be reached.
  port ? null,
}:
{
  config,
  lib,
  options,
  ...
}:
let
  host = config.networking.hostName;
  inherit (config.services.locket) secrets;
  # Whether the owner of the machine has defined an option, which this module defines with the priority 1400.
  isDefined = option: option.highestPrio < 1400;
  daemon = "${lib.getExe' package "locket"} host";

  esp = config.boot.loader.efi.efiSysMountPoint;
  credential = "${esp}/loader/credentials/locket-host.cred";
  # Reached before other services start, at a boot and in a switch.
  early = [
    "sysinit.target"
    "sysinit-reactivation.target"
  ];
in
{
  imports = [ ./host-options.nix ];

  options = {
    # A service that names a secret restarts when the secret changes.
    systemd.services = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule (
          { config, ... }:
          let
            text = builtins.toJSON {
              inherit (config)
                environment
                preStart
                script
                serviceConfig
                ;
            };
          in
          {
            restartTriggers = map builtins.toJSON (
              lib.attrValues (lib.filterAttrs (name: _: lib.hasInfix "/run/secrets/${name}" text) secrets)
            );
          }
        )
      );
    };

    # Only root reads the EFI partition, which has the credential.
    fileSystems = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule (
          { name, ... }:
          {
            config.options = lib.mkIf (name == esp) (
              lib.mkAfter [
                "fmask=0077"
                "dmask=0077"
              ]
            );
          }
        )
      );
    };
  };

  config = {
    assertions = [
      {
        assertion = config.boot.loader.systemd-boot.enable;
        message = "host `${host}` does not use systemd-boot: set `boot.loader.systemd-boot.enable`";
      }
      {
        # `systemd-bless-boot` finds no other.
        assertion =
          config.fileSystems ? ${esp}
          && lib.elem esp [
            "/boot"
            "/boot/efi"
            "/efi"
          ];
        message = "host `${host}` has no EFI partition at `/boot`, `/boot/efi` or `/efi`: set `fileSystems` and `boot.loader.efi.efiSysMountPoint`";
      }
      {
        assertion = config.boot.loader.systemd-boot.xbootldrMountPoint == null;
        message = "host `${host}` has a partition for boot entries: remove `boot.loader.systemd-boot.xbootldrMountPoint`";
      }
      {
        assertion = isDefined options.services.openssh.enable -> isDefined options.services.openssh.ports;
        message = "host `${host}` runs `sshd` without a port: set `services.openssh.ports` to `[ 22 ]`, or to `[ ]` if `locket run` is enough";
      }
    ];

    systemd.services = {
      locket = {
        description = "Locket";
        wantedBy = [ "multi-user.target" ];
        unitConfig.RequiresMountsFor = credential;
        path = [ config.nix.package ];
        environment = {
          LOCKET_SSHD = "/run/sshd.socket";
          LOCKET_PUBLIC = lib.mkIf public "1";
          LOCKET_PORT = lib.mkIf (port != null) (toString port);
        };
        # One restart at the end of a switch, if this unit has changed.
        stopIfChanged = false;
        serviceConfig = {
          ExecStart = daemon;
          LoadCredential = "locket:${credential}";
          # The daemon ends before the `systemd-run` that waits for the switch.
          KillMode = "mixed";
          # Each of 1,024 visitors has up to two open files.
          LimitNOFILE = 8192;
          Restart = "always";
          RestartSec = 5;
          RuntimeDirectory = "locket";
          StateDirectory = "locket";
          StateDirectoryMode = "0700";
        };
      };

      locket-secrets = lib.mkIf (secrets != { }) {
        description = "Decrypts the secrets of the system";
        wantedBy = early;
        before = early;
        # They make the users.
        after = [
          "systemd-sysusers.service"
          "userborn.service"
        ];
        unitConfig = {
          DefaultDependencies = false;
          RequiresMountsFor = [
            credential
            "/var/lib/locket"
          ];
        };
        restartTriggers = [ config.environment.etc."locket/secrets.json".source ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${daemon} secrets /run/current-system";
          LoadCredential = "locket:${credential}";
          RuntimeDirectory = "secrets";
          # A switch that changes a secret stops this unit, and the others keep theirs until it has started again.
          RuntimeDirectoryPreserve = true;
          RuntimeDirectoryMode = "0755";
        };
      };

      # Runs whenever `local-fs.target` starts, also after this has failed.
      missing-file-systems = {
        description = "Fails if a file system is missing";
        wantedBy = [ "local-fs.target" ];
        after = [ "local-fs.target" ];
        unitConfig.DefaultDependencies = false;
        serviceConfig.Type = "oneshot";
        script = ''
          required=$(systemctl show --property=Requires --value local-fs.target)
          missing=$(systemctl list-units --all --plain --no-legend --state=inactive,failed -- $required)
          [ -z "$missing" ] || { echo "$missing"; exit 1; }
        '';
      };

      # `boot-complete.target` starts it in a boot that systemd-boot counts. The unit of a switch starts it.
      locket-connected = {
        description = "Waits until the host has been connected";
        path = [ config.nix.package ];
        # Its failure keeps the boot from counting as good.
        requiredBy = [ "boot-complete.target" ];
        before = [ "boot-complete.target" ];
        unitConfig = {
          DefaultDependencies = false;
          FailureAction = "reboot";
        };
        restartIfChanged = false;
        serviceConfig = {
          Type = "oneshot";
          ExecStart = "${daemon} watch 600";
          # Whoever stops it, such as by `systemctl rescue`, does not cause a reboot.
          SuccessExitStatus = "SIGTERM";
        };
      };
    };

    # The command for whoever deploys from this host.
    environment.systemPackages = [ package ];
    nix.extraOptions = "extra-experimental-features = nix-command flakes";

    # A host remains reachable without one of its file systems, and `missing-file-systems` fails.
    systemd.enableEmergencyMode = lib.mkDefault false;
    # Removes the last secret, as `locket-secrets` does the others.
    systemd.tmpfiles.rules = lib.mkIf (secrets == { }) [ "R /run/secrets" ];

    # A switch starts each active target again, and would wait for `locket-connected`.
    systemd.targets.boot-complete.unitConfig.X-OnlyManualStart = true;

    # HTTP, HTTPS and the relay.
    networking.firewall.allowedTCPPorts = lib.mkIf public [
      80
      443
      3340
    ];
    networking.firewall.allowedUDPPorts = lib.optional (port != null) port;

    services.openssh = {
      enable = lib.mkOverride 1400 true;
      startWhenNeeded = true;
      ports = lib.mkOverride 1400 [ ];
      authorizedKeysFiles = [ "/run/locket/authorized_keys" ];
      # A session whose connection is dead does not hold back a reboot.
      settings.ClientAliveInterval = lib.mkDefault 60;
    };
    systemd.sockets.sshd.listenStreams = [ config.systemd.services.locket.environment.LOCKET_SSHD ];

    boot = {
      loader.grub.enable = lib.mkDefault false;
      loader.systemd-boot.bootCounting.enable = true;
      kernelParams = [
        "panic=10"
        "boot.panic_on_fail"
      ];
    };
  };
}
