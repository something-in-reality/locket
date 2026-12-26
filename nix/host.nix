# A NixOS host: the daemon `locket host`, its secrets, and how it switches to another system.
#
# This module and `locket` share:
#
# - `$CREDENTIALS_DIRECTORY/locket`: the credential of the host.
# - `locket host secrets <system>`: decrypts the secrets of the system into the directory `/run/secrets`.
# - `locket-connected.service`, which runs `locket host watch <seconds>`: it ends when the host has been connected, and
#   fails if the host has to reboot. The daemon starts it before a switch.
# - `$LOCKET_SSHD`: `sshd -i` serves each connection to this Unix socket, and accepts the keys in
#   `/run/locket/authorized_keys`, a file that the daemon writes, for every user.
{
  config,
  lib,
  options,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  host = config.networking.hostName;
  isDefined = option: lib.length option.definitions > 1;
  daemon = "${lib.getExe' cfg.package "locket"} host";

  esp = config.boot.loader.efi.efiSysMountPoint;
  credential = "${esp}/loader/credentials/locket-host.cred";
  # Reached before other services start, at a boot and in a switch.
  early = [
    "sysinit.target"
    "sysinit-reactivation.target"
  ];
in
{
  options = {
    services.locket = {
      package = lib.mkOption {
        type = lib.types.package;
        description = "The package with `locket`.";
      };
      secrets = lib.mkOption {
        type = lib.types.attrsOf lib.types.path;
        description = "The encrypted secrets, by their paths in `/run/secrets`.";
      };
      addresses = lib.mkOption {
        type = lib.types.attrsOf lib.types.port;
        default = { };
        example."mail.example.org" = 8080;
        description = ''
          The addresses of the services of this host that answer HTTP, and their ports at the loopback address. They
          are reached like the addresses of apps.
        '';
      };
      records = lib.mkOption {
        type = lib.types.listOf (lib.types.attrsOf lib.types.anything);
        default = [ ];
        description = "The DNS records of the services, with the fields of Cloudflare's API. One without a `type` has the addresses of the public hosts.";
      };
      public = lib.mkEnableOption "connections from outside the locket to the ports of HTTP, HTTPS and the relay";
    };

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
            restartTriggers = lib.attrValues (
              lib.filterAttrs (name: _: lib.hasInfix "/run/secrets/${name}" text) cfg.secrets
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
            config.options = lib.mkIf (name == esp) [ "umask=0077" ];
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
        assertion = config.fileSystems ? ${esp};
        message = "host `${host}` has no EFI partition at `${esp}`: set `fileSystems.\"${esp}\"`";
      }
      {
        # This module is one of the definitions of each option.
        assertion = isDefined options.services.openssh.enable -> isDefined options.services.openssh.ports;
        message = "host `${host}` runs `sshd`: set `services.openssh.ports`, or to `[ ]` for `locket run` alone";
      }
    ];

    systemd.services = {
      locket = {
        description = "Locket";
        wantedBy = [ "multi-user.target" ];
        unitConfig.RequiresMountsFor = credential;
        path = [ config.nix.package ];
        environment.LOCKET_SSHD = "/run/sshd.socket";
        # One restart at the end of a switch, if this unit has changed.
        stopIfChanged = false;
        serviceConfig = {
          ExecStart = daemon;
          LoadCredential = "locket:${credential}";
          # The daemon ends before the `systemd-run` that waits for the switch.
          KillMode = "mixed";
          Restart = "always";
          RestartSec = 5;
          RuntimeDirectory = "locket";
          StateDirectory = "locket";
        };
      };

      locket-secrets = lib.mkIf (cfg.secrets != { }) {
        description = "Decrypts the secrets of the system";
        wantedBy = early;
        before = early;
        unitConfig = {
          DefaultDependencies = false;
          RequiresMountsFor = [
            credential
            "/var/lib/locket"
          ];
        };
        restartTriggers = lib.attrValues cfg.secrets;
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${daemon} secrets /run/current-system";
          LoadCredential = "locket:${credential}";
          RuntimeDirectory = "secrets";
          RuntimeDirectoryMode = "0700";
        };
      };

      # `boot-complete.target` starts it in a boot that systemd-boot counts. The daemon starts it before a switch.
      locket-connected = {
        description = "Waits until the host has been connected";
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
        };
      };
    };

    # A switch starts each active target again, and would wait for `locket-connected`.
    systemd.targets.boot-complete.unitConfig.X-OnlyManualStart = true;

    # HTTP, HTTPS and the relay.
    networking.firewall.allowedTCPPorts = lib.mkIf cfg.public [
      80
      443
      3340
    ];

    services.openssh = {
      enable = true;
      startWhenNeeded = true;
      ports = [ ];
      authorizedKeysFiles = [ "/run/locket/authorized_keys" ];
    };
    systemd.sockets.sshd.listenStreams = [ config.systemd.services.locket.environment.LOCKET_SSHD ];

    boot = {
      loader.grub.enable = lib.mkDefault false;
      loader.systemd-boot.bootCounting = {
        enable = true;
        tries = 1;
      };
      kernelParams = [
        "panic=10"
        "boot.panic_on_fail"
      ];
    };
  };
}
