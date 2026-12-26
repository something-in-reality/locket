# A Mac's kernel, `darwinModules.locket`: `locketd`, the host's one locket process, the launchd
# daemon `locket` running as root with the umask 077, started at boot and again whenever it exits.
# Importing the module changes nothing until `services.locket.enable` is set. Its credential is by
# default `locket` in /Library/Application Support/locket, its state directory `state` beside it;
# each activation creates the directory and the state directory, root's alone, and the kernel's umask
# makes each file it writes so. Its standard error is /Library/Logs/locket.log.
#
# The `nix-darwin` component opens each sealed file of the host's modules below /run/secrets
# (nix/module.nix), root's and listed by root alone. It is below /run, nix-darwin's link to
# /private/var/run, which macOS clears at boot, so the daemon makes the directory at each start, before
# the kernel, and that of each user, `users/<user>`, whose inherited entry gives the user what is written
# in it to read. launchd's own `WatchPaths` restarts a daemon that reads such a file once.
#
# `locket-trial` switches the Mac's system beside `locketd`, as the launchd job `locket-trial`, which the `nix-darwin`
# component starts by /etc/locket/try of the system that runs. launchd starts the job at each boot too, and again
# if it is killed: a switch that has not ended then goes back. A boot alone does not undo one, as it starts what
# the activation copied to /Library/LaunchDaemons. What the last activation wrote is in /var/log/locket/trial.log.
#
# launchd runs the launcher, which runs the kernel or the activation as its child. The launcher is
# then the responsible process of each, so macOS's privacy permissions (TCC) are granted to the
# launcher: Full Disk Access, which nix-darwin's activation needs to update /Applications/Nix Apps
# outside a graphical session. A permission names its program by path and by the hash of its code,
# and the launcher changes with neither locket nor the locket's nixpkgs, so the permission is
# granted once.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.locket;
  launcher = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.launcher;
  support = "/Library/Application Support/locket";
  secrets = "/run/secrets";
  output = "/var/log/locket";

  profile = "/nix/var/nix/profiles/system";
  job = "org.nixos.locket-trial";

  # The profile names the system before it is activated: nix-darwin's daemon `activate-system`, which an activation
  # may start, makes what the profile names the current system.
  activate = pkgs.writeShellScript "locket-activate" ''
    if ! [ -e "$1/Library/LaunchDaemons/${job}.plist" ]; then
      echo "error: \`$1\` has no \`locket-trial\`, with which its activation would end half done: activate it by hand" >&2
      exit 1
    fi
    ${keep} "$1" || exit
    exec "$1/activate"
  '';

  keep = pkgs.writeShellScript "locket-keep" ''
    exec nix-env --profile ${profile} --set "$1"
  '';

  # The kernel, as the launcher runs it.
  kernel = lib.escapeShellArgs [
    launcher
    (lib.getExe' cfg.package "locketd")
    "run"
    "--credential"
    cfg.credential
    "--state"
    cfg.stateDirectory
    "--port"
    (toString cfg.port)
  ];
in
{
  imports = [
    (import ./common.nix { inherit self; })
    (import ./backup/darwin.nix { inherit self; })
    (import ../../system/system/component.nix "nix-darwin")
    (import ../../providers/hypervisor/component.nix { inherit self; })
  ];

  config = lib.mkMerge [
    # Where a Mac keeps the kernel's state, and its credential.
    {
      services.locket = {
        stateDirectory = "${support}/state";
        credential = lib.mkOptionDefault "${support}/locket";
      };
    }

    (lib.mkIf cfg.enable {
      # The user whose nix-darwin's settings of one user are: the host's first, unless a module says another. It goes
      # before hjem's own default, which refuses a Mac that names none.
      system.primaryUser = lib.mkIf (config.locket.users != [ ]) (
        lib.mkOverride 900 (lib.head config.locket.users)
      );

      system.activationScripts.preActivation.text = ''
        install -d -m 0700 "${support}" "${cfg.stateDirectory}" "${output}"
        # An activation starts each job again whose file changes, and this one runs it: launchd reads the new file
        # as the Mac starts.
        if [ -e /Library/LaunchDaemons/${job}.plist ]; then
          cp -f ${config.system.build.launchd}/Library/LaunchDaemons/${job}.plist /Library/LaunchDaemons/${job}.plist
        fi
      '';

      # The kernel runs the components of the new system, as its launcher passes on no signal but SIGTERM.
      system.activationScripts.postActivation.text = ''
        if ! /usr/bin/diff -r /etc/locket/components /run/current-system/etc/locket/components &> /dev/null; then
          /usr/bin/pkill -HUP -x locketd || true
        fi
      '';

      launchd.daemons.locket = {
        script = lib.mkMerge [
          (lib.mkBefore ''
            /usr/bin/install -d -o root -g wheel -m 0711 ${secrets} ${secrets}/users
          '')
          # Each user's directory, whose entry lets the user list the directories in it and read the files.
          (lib.concatMapStrings (user: ''
            if [ ! -d ${secrets}/users/${user} ]; then
              /usr/bin/install -d -o root -g wheel -m 0700 ${secrets}/users/${user}
              /bin/chmod +a "user:${user} allow list,search,file_inherit,directory_inherit" ${secrets}/users/${user}
            fi
          '') config.locket.users)
          (lib.mkAfter ''
            exec ${kernel}
          '')
        ];
        # nix, before launchd's own PATH.
        path = [
          config.nix.package
          "/usr/bin"
          "/bin"
          "/usr/sbin"
          "/sbin"
        ];
        serviceConfig = {
          RunAtLoad = true;
          KeepAlive = true;
          # 077: each file the kernel and its components write is root's alone.
          Umask = 63;
          StandardErrorPath = "/Library/Logs/locket.log";
        };
      };

      environment.etc = {
        "locket/try".source = pkgs.writeShellScript "locket-try" ''
          if /bin/launchctl print system/${job} | /usr/bin/grep -q 'pid = '; then exit 0; fi
          exec /bin/launchctl kickstart system/${job}
        '';
        # What the job runs. launchd gives it no `PATH`.
        "locket/trial".source = pkgs.writeShellScript "locket-trial" ''
          export PATH=${lib.makeBinPath [ config.nix.package ]}:/usr/bin:/bin:/usr/sbin:/sbin
          exec ${lib.getExe' cfg.package "locket-trial"} --folder "${cfg.stateDirectory}/nix-darwin" \
            --log ${output}/trial.log --limit ${config.locket.components.nix-darwin.settings.confirm-timeout} \
            --idle /usr/bin/true --activate ${activate} --keep ${keep} --restart /usr/bin/false
        '';
      };

      launchd.daemons.locket-trial = {
        command = lib.escapeShellArgs [
          launcher
          "${profile}/etc/locket/trial"
        ];
        serviceConfig = {
          RunAtLoad = true;
          KeepAlive.SuccessfulExit = false;
          StandardErrorPath = "/Library/Logs/locket.log";
        };
      };

      # The job by which release 5.0 activates this system, which would end with it.
      launchd.daemons.locket-activate = {
        command = lib.escapeShellArgs [
          launcher
          "/nix/var/nix/profiles/system/activate"
        ];
        serviceConfig = {
          RunAtLoad = false;
          KeepAlive = false;
          StandardOutPath = "${output}/activate.log";
          StandardErrorPath = "${output}/activate.log";
        };
      };
    })
  ];
}
