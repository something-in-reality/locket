# A NixOS host: `locketd`, its secrets, and how it switches to another system.
#
# This module and `locketd` share:
#
# - `$CREDENTIALS_DIRECTORY/locket`: the credential of the host.
# - `/run/locket/connected`: `locketd` creates it once it has connected to a relay or another host.
# - `/var/lib/locket/secrets/<name>`: the secrets of the system `/nix/store/<name>`, which `locketd` writes before it
#   switches. `locketd secrets` decrypts those of `/run/current-system` into the directory `/run/secrets`.
# - `locket-switch <path>`: `locketd` runs it for the system of the current configuration, also after a start. Its status
#   is the outcome: 0 if the system runs, 3 if its boot has failed, 4 if a reboot is pending, and any other if the switch
#   has failed. It restarts `locketd` when it has switched.
# - `/run/sshd.socket`: `sshd -i` serves each connection, and accepts the keys in `/run/locket/authorized_keys`, a file that
#   `locketd` writes, for every user.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locketd;
  locketd = lib.getExe' cfg.package "locketd";

  esp = config.boot.loader.efi.efiSysMountPoint;
  credential = "${esp}/loader/credentials/locket.cred";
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
        # Waits for a new connection from here on, as the switch can end in emergency mode, which stops this script.
        rm -f /run/locket/connected
        systemctl start --no-block locket-connected
        if ! "$system/bin/switch-to-configuration" switch && [ "$(readlink -f /run/current-system)" != "$system" ]; then
          touch /run/locket/connected
          exit 1
        fi
        systemctl restart locketd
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
    services.locketd = {
      package = lib.mkOption {
        type = lib.types.package;
        description = "The package with `locketd`.";
      };
      secrets = lib.mkOption {
        type = lib.types.attrsOf lib.types.path;
        description = "The encrypted secrets, by their paths in `/run/secrets`.";
      };
      public = lib.mkEnableOption "connections from outside the locket to the ports of HTTP, HTTPS and the relay";
      certificates = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "mail.example.org" ];
        description = ''
          The names, besides those of apps, for which a public host obtains a certificate. The file
          `/run/certificates/<name>` contains the private key and the chain in the PEM format. Only root can read it,
          and it appears when the first certificate has been issued.
        '';
      };
    };

    locket.records = lib.mkOption {
      type = lib.types.listOf (lib.types.attrsOf lib.types.anything);
      default = [ ];
      apply = map (record: { ttl = 1; } // record);
      example = [
        { name = "mail.example.org"; }
        {
          name = "example.org";
          type = "MX";
          content = "mail.example.org";
          priority = 10;
        }
      ];
      description = ''
        The DNS records of the services, with the fields of Cloudflare's API. One without a type has the addresses of the
        public hosts.
      '';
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
  };

  config = {
    systemd.services = {
      locketd = {
        description = "Locket";
        wantedBy = [ "multi-user.target" ];
        unitConfig.RequiresMountsFor = credential;
        path = [
          config.nix.package
          (pkgs.writeShellScriptBin "locket-switch" ''
            # In a unit of its own, which continues when `locketd` restarts, and one after another.
            exec systemd-run --quiet --collect --wait --setenv=PATH="$PATH" --property=SyslogIdentifier=locket-switch \
              ${lib.getExe' pkgs.util-linux "flock"} /run/lock/locket-switch ${switch} "$1"
          '')
        ];
        restartIfChanged = false;
        serviceConfig = {
          ExecStart = locketd;
          LoadCredential = "locket:${credential}";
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
          ExecStart = "${locketd} secrets";
          LoadCredential = "locket:${credential}";
          RuntimeDirectory = "secrets";
          RuntimeDirectoryMode = "0700";
        };
      };

      # `boot-complete.target` starts it in a boot that systemd-boot counts, and `locket-switch` after a switch.
      locket-connected = {
        description = "Reboots unless locketd connects or the system has booted before";
        requiredBy = [ "boot-complete.target" ];
        before = [ "boot-complete.target" ];
        unitConfig.DefaultDependencies = false;
        restartIfChanged = false;
        path = [ pkgs.jq ];
        environment.LIMIT = "600";
        serviceConfig.Type = "oneshot";
        script = ''
          until [ -e /run/locket/connected ]; do
            if [ $SECONDS -ge $LIMIT ]; then
              # A system that has booted before has an entry without a counter.
              if ${entriesOf "/run/current-system"} | grep -qvF +; then exit; fi
              ${isLoggedIn} || { systemctl reboot; exit 1; }
            fi
            sleep 1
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

    fileSystems.${esp}.options = [ "umask=0077" ];
    boot = {
      loader.systemd-boot = {
        enable = true;
        bootCounting = {
          enable = true;
          tries = 1;
        };
      };
      kernelParams = [
        "panic=10"
        "boot.panic_on_fail"
      ];
    };
  };
}
