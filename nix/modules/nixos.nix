# A NixOS host's kernel, `nixosModules.locket`: `locketd`, the host's one locket process, the
# systemd service `locket`, started at boot and restarted whenever it exits. Importing the module
# changes nothing until `services.locket.enable` is set; host.nix is the profile of the disk and
# boot a host of a locket has. It runs as root. Each file it creates is root's
# alone; its state directory holds the kernel's declaration and store and each component's state.
#
# Its credential is systemd's credential `locket`, which the unit loads (`LoadCredential=`) from
# `services.locket.credential`, by default /loader/credentials/locket.cred on the ESP, where
# systemd keeps credentials on the ESP. The image is generic; a provider writes the file into the
# disk it makes, and a person who brings a machine installs the same file. A unit that starts
# before its credential is there exits and is started again.
#
# A counted boot (host.nix) is confirmed by the `nixos` component, which writes
# /run/locket/confirmed once another host of the locket has answered it.
# locket-boot-check.service, which boot-complete.target requires, waits for the file on a counted
# boot not yet blessed; unconfirmed within the confirm timeout of the kernel's start it fails, and the
# host reboots, so systemd-boot falls back to the entry before. It exists only where systemd-boot counts boots.
# /run/locket is the service's runtime directory, kept until the next boot.
#
# `locket-trial` switches the host's system beside `locketd`, in a transient unit of its own, which no activation
# touches. The `nixos` component starts it by /etc/locket/try of the system that runs. What the last activation wrote
# is in /var/log/locket/trial.log.
#
# The `nixos` component opens each sealed file of the host's modules below /run/secrets (nix/module.nix),
# root's and listed by root alone; the directory of a user there, `users/<user>`, carries a default ACL
# that gives the user what is written in it to read.
#
# A service whose unit, environment, scripts or `restartTriggers` name such a file, or a certificate of
# `locket.serve`, is restarted each time the file is written: for its file <n>, the path unit `locket-restart-<service>-<n>`
# starts `locket-restart@<service>:<n>.service`, a unit of its own, as systemd forgets what is written
# while the unit that a path unit starts runs. A service that failed, as those do that start before the
# first files are written, starts then; one that does not run, as its timer has not started it, does not.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  inherit (config.locket) sealed;

  secrets = "/run/secrets";
  certificates = "${cfg.stateDirectory}/proxy/certificates";

  profile = "/nix/var/nix/profiles/system";

  # Waits until nobody else runs `switch-to-configuration`, as a second one fails at once.
  idle = ''
    lock=/run/nixos/switch-to-configuration.lock
    if [ -e $lock ]; then flock $lock true; fi
  '';

  # Before `switch-to-configuration` of the system `$1`. The system that the profile names was checked as it was
  # installed, and nothing may keep the host from going back to it.
  switches = ''
    ${idle}
    if [ "$(readlink -f ${profile})" = "$1" ]; then export NIXOS_NO_CHECK=1; fi
  '';

  # The programs of the scripts of `locket-trial`, whose unit has no others.
  programs = lib.makeBinPath [
    pkgs.coreutils
    pkgs.util-linux
    config.systemd.package
    config.nix.package
  ];

  try = pkgs.writeShellScript "locket-try" ''
    export PATH=${programs}
    if [ "$(systemctl show --property=ActiveState --value locket-trial)" != inactive ]; then exit 0; fi
    exec systemd-run --unit=locket-trial --collect --quiet --service-type=exec --setenv=PATH=${programs} \
      --property=Restart=on-failure --property=RestartSec=10 --property=StartLimitIntervalSec=0 \
      ${lib.getExe' cfg.package "locket-trial"} --folder ${cfg.stateDirectory}/nixos \
      --log /var/log/locket/trial.log --limit ${confirmTimeout} \
      --idle ${pkgs.writeShellScript "locket-idle" idle} \
      --activate ${pkgs.writeShellScript "locket-activate" ''
        ${switches}
        exec "$1/bin/switch-to-configuration" test
      ''} \
      --keep ${pkgs.writeShellScript "locket-keep" ''
        ${switches}
        # The timer by which release 5.0 goes back.
        systemctl --quiet stop locket-rollback.timer 2> /dev/null || true
        nix-env --profile ${profile} --set "$1" || exit
        exec "$1/bin/switch-to-configuration" boot
      ''} \
      --restart ${pkgs.writeShellScript "locket-reboot" "exec systemctl reboot"}
  '';

  # Each sealed file's place on the machine, with where it is opened.
  opened = lib.mapAttrs' (
    path: _:
    let
      user = builtins.match "users/([^/]+)/(.+)" path;
      home = config.users.users.${lib.head user}.home;
    in
    lib.nameValuePair (
      if user == null then "/${path}" else "${home}/${lib.last user}"
    ) "${secrets}/${path}"
  ) sealed;

  services = lib.filterAttrs (_: service: service.enable) config.systemd.services;

  # Each absolute path that `value`, of what a service says, names. A path ends before a space, a quote, or what
  # divides words for a shell or systemd.
  paths =
    value:
    let
      text = builtins.unsafeDiscardStringContext (builtins.toJSON value);
      words = builtins.split "(/[^][:space:]\"'\\:;,()<>|&{}`[]+)" text;
    in
    lib.unique (map (word: lib.removeSuffix "/" (lib.head word)) (lib.filter lib.isList words));

  # The paths that each service names, by service.
  named = lib.mapAttrs (
    _: service:
    paths {
      inherit (service)
        environment
        postStart
        postStop
        preStart
        preStop
        reload
        restartTriggers
        script
        serviceConfig
        ;
    }
  ) services;

  # The first directory of the `StateDirectory` of `service`, of which systemd keeps those of a dynamic
  # user in /var/lib/private.
  stateOf =
    { enable, serviceConfig, ... }:
    let
      stated = lib.concatMap (lib.splitString " ") (lib.toList (serviceConfig.StateDirectory or [ ]));
      first = directory: lib.head (lib.splitString "/" (lib.head (lib.splitString ":" directory)));
      dynamic = serviceConfig.DynamicUser or false;
    in
    lib.optionals enable (
      map (directory: "/var/lib/${if dynamic then "private" else first directory}") stated
    );

  # Whether `path` is where a sealed file is opened, or a directory of any below /run/secrets.
  isSealed =
    path:
    lib.hasPrefix "${secrets}/" path
    && lib.any (file: file == path || lib.hasPrefix "${path}/" file) (lib.attrValues opened);
  isStorage = lib.hasPrefix "${secrets}/storage/";

  # Whether systemd completes `path`, as it does `%i`.
  isPattern = lib.hasInfix "%";

  # What is written last where the file at `path` changes: the sealed file, or the certificate's chain.
  written =
    path:
    let
      file = opened.${path} or path;
      hostname = lib.head (lib.splitString "/" (lib.removePrefix "${certificates}/" path));
    in
    lib.optional (isSealed file) file
    ++ lib.optional (lib.hasPrefix "${certificates}/" path) "${certificates}/${hostname}/chain.pem";

  restarts = lib.filterAttrs (_: files: files != [ ]) (
    lib.mapAttrs (_: files: lib.unique (lib.concatMap written files)) named
  );

  # The longest a counted boot waits for its confirmation.
  confirmTimeout = config.locket.components.nixos.settings.confirm-timeout;
in
{
  imports = [
    (import ./common.nix { inherit self; })
    (import ./relay.nix { inherit self; })
    ./backup/nixos.nix
    (import ../../system/system/component.nix "nixos")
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
      environment.etc."locket/try".source = try;

      systemd.services = {
        locket = {
          description = "locket kernel";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ];
          unitConfig.RequiresMountsFor = [ cfg.credential ];
          # A switch that changes the unit restarts it in place, and one that changes a component's file alone
          # reloads it.
          stopIfChanged = false;
          reloadTriggers = lib.mapAttrsToList (_: component: component.file) config.locket.components;
          path = [ config.nix.package ];
          startLimitIntervalSec = 0;
          serviceConfig = {
            # The kernel tells systemd once it serves, so a start within an activation succeeds only
            # where the kernel started, and once it has read the components of a new system.
            Type = "notify-reload";
            ExecStart = lib.concatStringsSep " " [
              (lib.getExe' cfg.package "locketd")
              "run"
              "--credential %d/locket"
              "--state %S/locket"
              "--port ${toString cfg.port}"
            ];
            LoadCredential = [ "locket:${cfg.credential}" ];
            StateDirectory = "locket";
            StateDirectoryMode = "0700";
            # wasmtime's cache of each component compiled: `$CACHE_DIRECTORY`, which the kernel reads.
            CacheDirectory = "locket";
            # The files of the current boot: the confirmation of a counted boot.
            RuntimeDirectory = "locket";
            RuntimeDirectoryMode = "0700";
            RuntimeDirectoryPreserve = "yes";
            # What an activation wrote.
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

        "locket-restart@" = {
          description = "restart of a service whose credential changed (%i)";
          startLimitIntervalSec = 0;
          serviceConfig.Type = "oneshot";
          scriptArgs = "%i";
          script = ''
            service=''${1%:*}
            if [ "$(systemctl show --property=ActiveState --value "$service")" != inactive ]; then
              systemctl reset-failed "$service"
              systemctl restart --no-block "$service"
            fi
          '';
        };
      };

      systemd.paths = lib.concatMapAttrs (
        service: files:
        lib.listToAttrs (
          lib.imap1 (
            n: file:
            lib.nameValuePair "locket-restart-${service}-${toString n}" {
              wantedBy = [ "paths.target" ];
              pathConfig = {
                PathChanged = file;
                Unit = "locket-restart@${service}:${toString n}.service";
              };
            }
          ) files
        )
      ) restarts;

      locket.kept.mounted = lib.concatMap stateOf (lib.attrValues config.systemd.services);

      assertions = lib.concatLists (
        lib.mapAttrsToList (
          service:
          map (path: {
            assertion = !lib.hasPrefix "${secrets}/" path || isSealed path || isStorage path || isPattern path;
            message = "the service `${service}` reads `${path}`, a sealed file that no module of the host has: `locket seal <module>/root/run/secrets/${lib.removePrefix "${secrets}/" path}.secret`";
          })
        ) (lib.mapAttrs (_: service: paths service.serviceConfig) services)
      );

      # A module puts a sealed file below /run/secrets itself for a service.
      warnings = lib.concatLists (
        lib.mapAttrsToList (
          path: file:
          lib.optional
            (
              lib.hasInfix "/root/run/secrets/" file
              && !lib.any (lib.any (named: lib.hasPrefix "${named}/" "${secrets}/${path}/")) (
                lib.attrValues restarts
              )
            )
            "no service names `${secrets}/${path}`, so none restarts when `${file}` changes: say which reads it, by `systemd.services.<service>.restartTriggers = [ \"${secrets}/${path}\" ];`"
        ) sealed
      );

      systemd.tmpfiles.settings.locket =
        lib.genAttrs [ secrets "${secrets}/users" ] (_: {
          d = {
            mode = "0711";
            user = "root";
            group = "root";
          };
        })
        # The ACL states its mask: tmpfiles sets the directory's mode again at each run, which sets the mask
        # to the mode's group bits, none.
        // lib.genAttrs' config.locket.users (
          user:
          lib.nameValuePair "${secrets}/users/${user}" {
            d = {
              mode = "0700";
              user = "root";
              group = "root";
            };
            "A+".argument = "u:${user}:rX,m::rx,d:u:${user}:rx,d:m::rx";
          }
        );

      # The host's own firewall admits its endpoint's port, so a peer reaches the endpoint directly
      # wherever the network before the host admits it.
      networking.firewall.allowedUDPPorts = [ cfg.port ];
    })

    # The wait for a counted boot's confirmation, where systemd-boot counts boots.
    (lib.mkIf (cfg.enable && config.boot.loader.systemd-boot.bootCounting.enable) {
      systemd.services.locket-boot-check = {
        description = "locket's confirmation of a counted boot";
        requiredBy = [ "boot-complete.target" ];
        before = [ "boot-complete.target" ];
        # The confirm timeout begins once the kernel serves, or has failed to, so no slow boot uses it up.
        after = [ "locket.service" ];
        restartIfChanged = false;
        unitConfig = {
          FailureAction = "reboot";
          RequiresMountsFor = config.boot.loader.efi.efiSysMountPoint;
        };
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          TimeoutStartSec = confirmTimeout;
        };
        # systemd calls a boot that used its entry's last try `dirty`. A host each of whose entries has
        # been tried has none to go back to, so it keeps the boot.
        script = ''
          case "$(${config.systemd.package}/lib/systemd/systemd-bless-boot status)" in
            indeterminate | dirty) ;;
            *) exit 0 ;;
          esac
          ls ${config.boot.loader.efi.efiSysMountPoint}/loader/entries | grep -qvF -- +0- || exit 0
          until [ -e /run/locket/confirmed ]; do sleep 5; done
        '';
      };
    })
  ];
}
