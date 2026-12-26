# A NixOS host: the daemon `locket host`, its secrets, and how it switches to another system.
#
# This module and the daemon share:
#
# - `$CREDENTIALS_DIRECTORY/locket`: the credential of the host.
# - `/run/locket/connected`: the daemon creates it every 10 s while it is connected to a relay or another host.
# - `/var/lib/locket/secrets/<name>`: the secrets of the system `/nix/store/<name>`, which the daemon writes before it
#   switches. `locket host secrets` decrypts those of `/run/current-system` into the directory `/run/secrets`.
# - `locket-switch <path>`: the daemon runs it for the system of the current configuration, also after a start. Its status
#   is the outcome: 0 if the system runs, 3 if its boot has failed, 4 if a reboot is pending, and any other if the switch
#   has failed. The switch restarts the daemon if its unit has changed.
# - `/run/sshd.socket`: `sshd -i` serves each connection, and accepts the keys in `/run/locket/authorized_keys`, a file that
#   the daemon writes, for every user.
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

  profile = "/nix/var/nix/profiles/system";

  # The boot entries of a system. systemd-boot appends `+<tries left>` to the name of one that has not started yet, and
  # `+0-1` to that of one that has failed.
  entriesOf =
    system: ''grep -ls "init=$(readlink -f ${system})/" ${esp}/loader/entries/nixos-*.conf'';

  # Whether the kernel and the switch inhibitors of the next boot are those of this one.
  isBooted =
    let
      parts = system: "$(readlink -f ${system}/{kernel,initrd,kernel-modules,switch-inhibitors})";
    in
    ''[ "${parts "/run/booted-system"}" = "${parts profile}" ]'';

  # Whether a user has a session. One in the state `closing` has ended and left processes behind.
  isLoggedIn = "loginctl show-session --property=State --value $(${userSessions}) | grep -qxE 'active|online'";
  userSessions = ''loginctl list-sessions --json=short | jq -r '.[] | select(.class | startswith("user")).session' '';

  switch = pkgs.writeShellScript "locket-switch" ''
    set -e
    system=$(readlink -f "$1")
    if [ "$(readlink -f /run/current-system ${profile} | uniq)" != "$system" ]; then
      if ${entriesOf "$system"} | grep -qF +0-; then exit 3; fi
      nix-env --profile ${profile} --set "$system"
      if "$system/bin/switch-to-configuration" check; then
        # It starts first, as the switch can end in emergency mode, which stops this script.
        systemctl start --no-block locket-connected
        "$system/bin/switch-to-configuration" switch || [ "$(readlink -f /run/current-system)" = "$system" ]
      else
        "$system/bin/switch-to-configuration" boot
      fi
    fi
    if ${isBooted}; then exit; fi
    systemctl start locket-reboot
    exit 4
  '';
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
        path = [
          config.nix.package
          (pkgs.writeShellScriptBin "locket-switch" ''
            # In a unit of its own, which continues when the daemon restarts, and one after another.
            exec systemd-run --quiet --collect --wait --setenv=PATH="$PATH" --property=SyslogIdentifier=locket-switch \
              ${lib.getExe' pkgs.util-linux "flock"} /run/lock/locket-switch ${switch} "$1"
          '')
        ];
        # One restart at the end of a switch, if this unit has changed.
        stopIfChanged = false;
        serviceConfig = {
          ExecStart = daemon;
          LoadCredential = "locket:${credential}";
          # The daemon ends before the `locket-switch` that waits for its restart.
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
          ExecStart = "${daemon} secrets";
          LoadCredential = "locket:${credential}";
          RuntimeDirectory = "secrets";
          RuntimeDirectoryMode = "0700";
        };
      };

      # `boot-complete.target` starts it in a boot that systemd-boot counts, and `locket-switch` after a switch.
      locket-connected = {
        description = "Reboots unless the host connects or the system has booted before";
        requiredBy = [ "boot-complete.target" ];
        before = [ "boot-complete.target" ];
        unitConfig.DefaultDependencies = false;
        restartIfChanged = false;
        path = [
          pkgs.jq
          pkgs.util-linux
        ];
        environment.LIMIT = "600";
        serviceConfig.Type = "oneshot";
        script = ''
          while :; do
            SECONDS=0
            flock --timeout "$LIMIT" /run/lock/locket-switch true || true
            system=$(readlink -f /run/current-system)
            # The daemon notices after up to 20 s that the switch has broken its connection.
            sleep 30
            rm -f /run/locket/connected
            until [ -e /run/locket/connected ]; do
              if [ $SECONDS -ge $LIMIT ]; then
                # A system that has booted before has an entry without a counter.
                if ${entriesOf "/run/current-system"} | grep -qvF +; then exit; fi
                ${isLoggedIn} || { systemctl reboot; exit 1; }
              fi
              sleep 1
            done
            # Begins again if another switch has begun in the meantime.
            if flock --nonblock /run/lock/locket-switch true && [ "$(readlink -f /run/current-system)" = "$system" ]; then
              exit
            fi
          done
        '';
      };

      locket-reboot = {
        description = "Reboots once nobody is logged in";
        path = [ pkgs.jq ];
        script = ''
          until ${isBooted}; do
            ${isLoggedIn} || { systemctl reboot; exit; }
            sleep 10
          done
        '';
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
    systemd.sockets.sshd.listenStreams = [ "/run/sshd.socket" ];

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
