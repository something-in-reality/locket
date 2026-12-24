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
# The `nix-darwin` component switches the host's system through `proc`, with nix and launchctl
# from the daemon's PATH. It sets the profile and starts the launchd job `locket-activate`, which
# runs the profile's `activate` apart from the kernel, so an activation that reloads the daemon
# `locket` runs to its end; the job writes its output to /var/log/locket/activate.log, which the
# component reads.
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
    ../../system/nix-darwin/component.nix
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
      system.activationScripts.preActivation.text = ''
        install -d -m 0700 "${support}" "${cfg.stateDirectory}" "${output}"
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
