# A NixOS host's kernel, `nixosModules.locket`: `locketd`, the host's one locket process, the
# systemd service `locket`, started at boot and restarted whenever it exits. Importing the module
# changes nothing until `services.locket.enable` is set; host.nix is the profile of the disk and
# boot a host of a locket has. It runs as root: the `nixos` component switches the host's system
# through `proc` with nix, systemctl and systemd-bless-boot from the service's PATH. Each file it
# creates is root's alone; its state directory holds the kernel's declaration and store and each
# component's state.
#
# Its credential is systemd's credential `locket`, which the unit loads (`LoadCredential=`) from
# `services.locket.credential`, by default /loader/credentials/locket.cred on the ESP, where
# systemd keeps credentials on the ESP. The image is generic; a provider writes the file into the
# disk it makes, and a person who brings a machine installs the same file. A unit that starts
# before its credential is there exits and is started again.
#
# A counted boot (host.nix) is confirmed by the `nixos` component, which writes
# /run/locket/confirmed once the database has recorded the host running the system it booted.
# locket-boot-check.service, which boot-complete.target requires, waits for the file on a counted
# boot not yet blessed; unconfirmed within the confirm timeout it fails, and the host reboots, so
# systemd-boot falls back to the entry before. It exists only where systemd-boot counts boots.
# /run/locket is the service's runtime directory, kept until the next boot.
#
# Each transient unit that activates a system writes its output to /var/log/locket/<unit>.log, the
# service's logs directory, which the `nixos` component reads when the unit fails.
#
# The `secrets` component writes each file of `locket.secrets` at its path below
# `locket.secretsDirectory`, root's and listed by root alone; an owner's directory below it,
# `<owner>`, carries a default ACL giving the owner each file written there to read. Each time a
# file whose `restartUnits` lists units is written, the path unit `locket-secret-<name>` starts
# `locket-secret-<name>.service`, which restarts each of those units, or starts it where it does
# not run.
#
# `edge` writes the certificate of each hostname of `locket.serve` below its state directory, the
# key before the chain. Each time the chain of a hostname whose `certificate.restartUnits` lists
# units is written, the path unit `locket-certificate-<hostname>` starts
# `locket-certificate-<hostname>.service`, which restarts each of those units.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  directory = config.locket.secretsDirectory;
  owners = config.locket.secretOwners;

  # The files of `locket.secrets` whose writing restarts units, by name.
  restarting = lib.filterAttrs (_: secret: secret.restartUnits != [ ]) config.locket.secrets;

  # The hostnames of `locket.serve` whose certificate's writing restarts units, by hostname.
  certified = lib.filterAttrs (_: served: served.certificate.restartUnits != [ ]) config.locket.serve;

  # The confirm timeout, the `nixos` component's setting: the longest a counted boot waits for its
  # confirmation.
  confirmTimeout =
    (lib.importTOML ../../components/system/nixos/component.toml).settings."confirm-timeout";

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
    (import ./common.nix { inherit self; })
    (import ./relay.nix { inherit self; })
  ];

  config = lib.mkMerge [
    # Where a NixOS host keeps the kernel's state, and its credential.
    {
      services.locket = {
        stateDirectory = "/var/lib/locket";
        credential = lib.mkOptionDefault "${config.boot.loader.efi.efiSysMountPoint}/loader/credentials/locket.cred";
      };
    }

    (lib.mkIf cfg.enable {
      systemd.services = {
        locket = {
          description = "locket kernel";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ];
          unitConfig.RequiresMountsFor = [ cfg.credential ];
          # A switch that changes the unit restarts it in place.
          stopIfChanged = false;
          path = [
            config.nix.package
            bless
            # The `shell` component's `sshd`.
            pkgs.openssh
          ];
          startLimitIntervalSec = 0;
          serviceConfig = {
            # The kernel tells systemd once it serves, so a start within an activation succeeds only
            # where the kernel started.
            Type = "notify";
            ExecStart = lib.concatStringsSep " " [
              (lib.getExe' cfg.package "locketd")
              "--credential %d/locket"
              "--state %S/locket"
              "--port ${toString cfg.port}"
            ];
            LoadCredential = [ "locket:${cfg.credential}" ];
            # A user's sshd reads the authorized key under the state directory, so every user passes
            # through it.
            StateDirectory = "locket";
            StateDirectoryMode = "0711";
            # wasmtime's cache of each component compiled: `$CACHE_DIRECTORY`, which the kernel reads.
            CacheDirectory = "locket";
            # The files of the current boot: the confirmation of a counted boot.
            RuntimeDirectory = "locket";
            RuntimeDirectoryMode = "0700";
            RuntimeDirectoryPreserve = "yes";
            # The output of each transient unit that activates a system.
            LogsDirectory = "locket";
            LogsDirectoryMode = "0700";
            UMask = "0077";
            LimitNOFILE = 524288;
            # A host that never receives its declaration is read on its console.
            StandardOutput = "journal+console";
            StandardError = "journal+console";
            Restart = "always";
            RestartSec = "5s";
          };
        };

      }
      // lib.mapAttrs' (
        name: secret:
        lib.nameValuePair "locket-secret-${name}" {
          description = "restart of the units that read the sealed file ${name}";
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${config.systemd.package}/bin/systemctl restart ${lib.escapeShellArgs secret.restartUnits}";
          };
        }
      ) restarting
      // lib.mapAttrs' (
        name: served:
        lib.nameValuePair "locket-certificate-${name}" {
          description = "restart of the units that read the certificate of ${name}";
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${config.systemd.package}/bin/systemctl restart ${lib.escapeShellArgs served.certificate.restartUnits}";
          };
        }
      ) certified;

      systemd.paths =
        lib.mapAttrs' (
          name: secret:
          lib.nameValuePair "locket-secret-${name}" {
            wantedBy = [ "paths.target" ];
            pathConfig.PathChanged = secret.path;
          }
        ) restarting
        // lib.mapAttrs' (
          name: served:
          lib.nameValuePair "locket-certificate-${name}" {
            wantedBy = [ "paths.target" ];
            pathConfig.PathChanged = served.certificate.chain;
          }
        ) certified;

      systemd.tmpfiles.settings.locket = {
        ${directory}.d = {
          mode = "0711";
          user = "root";
          group = "root";
        };
        # The binary caches the system components write, from which `nix copy` adds what a host
        # fetches from its builder or the operator copies to a builder.
        "/var/cache/locket/nix".d = {
          mode = "0700";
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
      networking.firewall.allowedUDPPorts = [ cfg.port ];

      # `ssh` runs `sshd -i` from locket's closure for each request: its privilege separation user,
      # and PAM's `sshd` service opening a logind session for each login.
      users.users.sshd = {
        isSystemUser = true;
        group = "sshd";
        description = "SSH privilege separation user";
      };
      users.groups.sshd = { };
      security.pam.services.sshd.startSession = true;
    })

    # The wait for a counted boot's confirmation, where systemd-boot counts boots.
    (lib.mkIf (cfg.enable && config.boot.loader.systemd-boot.bootCounting.enable) {
      systemd.services.locket-boot-check = {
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
        path = [ bless ];
        script = ''
          [ "$(systemd-bless-boot status)" = indeterminate ] || exit 0
          until [ -e /run/locket/confirmed ]; do sleep 5; done
        '';
      };
    })
  ];
}
