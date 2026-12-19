# A Mac's kernel, `darwinModules.locket`: `locketd`, the host's one locket process, the launchd
# daemon `locket` running as root with the umask 077, started at boot and again whenever it exits.
# Importing the module changes nothing until `services.locket.enable` is set. Its credential is by
# default `locket` in /Library/Application Support/locket, its state directory `state` beside it;
# each activation creates the directory and the state directory, mode 0711, and the kernel's umask
# makes each file it writes root's alone. Its standard error is /Library/Logs/locket.log.
#
# The `nix-darwin` component writes each file of `locket.secrets` at its path below
# `locket.secretsDirectory`, root's and listed by root alone. It is below /run, nix-darwin's link
# to /private/var/run, which macOS clears at boot, so the daemon makes the directory at each
# start, before the kernel, and each owner's below it, root's, whose inherited entry gives the
# owner each file written there to read. Each time a file whose `restartUnits` lists daemons is
# written, the daemon `locket-secret-<name>` restarts each of them (`launchctl kickstart -k`), or
# starts it where it does not run.
#
# `edge` writes the certificate of each hostname of `locket.serve` below its state directory, the
# key before the chain. Each time the chain of a hostname whose `certificate.restartUnits` lists
# daemons is written, the daemon `locket-certificate-<hostname>` restarts each of them.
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
  secrets = config.locket.secretsDirectory;
  output = "/var/log/locket";

  owners = config.locket.secretOwners;

  # The files of `locket.secrets` whose writing restarts daemons, by name.
  restarting = lib.filterAttrs (_: secret: secret.restartUnits != [ ]) config.locket.secrets;

  # The hostnames of `locket.serve` whose certificate's writing restarts daemons, by hostname.
  certified = lib.filterAttrs (_: served: served.certificate.restartUnits != [ ]) config.locket.serve;

  # The launchd daemon `label` that restarts each daemon of `daemons` each time `path` is
  # written (`launchctl kickstart -k`), or starts it where it does not run.
  restarter =
    label: daemons: path:
    let
      kickstart =
        daemon:
        lib.escapeShellArgs [
          "/bin/launchctl"
          "kickstart"
          "-k"
          "system/${config.launchd.daemons.${daemon}.serviceConfig.Label}"
        ];
    in
    lib.nameValuePair "${label}.plist" {
      text = lib.generators.toPlist { escape = true; } {
        Label = label;
        ProgramArguments = [
          "/bin/sh"
          "-c"
          (lib.concatMapStringsSep "; " kickstart daemons)
        ];
        WatchPaths = [ path ];
        RunAtLoad = false;
        KeepAlive = false;
      };
    };

  # The kernel, as the launcher runs it.
  kernel = lib.escapeShellArgs [
    launcher
    (lib.getExe' cfg.package "locketd")
    "--credential"
    cfg.credential
    "--state"
    cfg.stateDirectory
    "--port"
    (toString cfg.port)
  ];
in
{
  imports = [ (import ./common.nix { inherit self; }) ];

  config = lib.mkMerge [
    # Where a Mac keeps the kernel's state, and its credential.
    {
      services.locket = {
        stateDirectory = "${support}/state";
        credential = lib.mkOptionDefault "${support}/locket";
      };
    }

    (lib.mkIf cfg.enable {
      # Each sealed file's and each certificate's restart of its daemons, started each time the file
      # is written.
      environment.launchDaemons =
        lib.mapAttrs' (
          name: secret: restarter "org.nixos.locket-secret-${name}" secret.restartUnits secret.path
        ) restarting
        // lib.mapAttrs' (
          name: served:
          restarter "org.nixos.locket-certificate-${name}" served.certificate.restartUnits
            served.certificate.chain
        ) certified;

      # The support and state directories are searched by every user, as a user's sshd reads the
      # authorized key under the state directory; what the kernel writes there is its own alone.
      # The system components write binary caches to /var/cache/locket/nix, from which `nix copy`
      # adds what the Mac fetches or the operator copies to it.
      system.activationScripts.preActivation.text = ''
        install -d -m 0711 "${support}" "${cfg.stateDirectory}"
        install -d -m 0700 "${output}" /var/cache/locket/nix
      '';

      launchd.daemons.locket = {
        script = lib.mkMerge [
          (lib.mkBefore ''
            /usr/bin/install -d -o root -g wheel -m 0711 ${secrets}
          '')
          # Each owner's directory, root's, made where it is absent, which the owner lists, and whose
          # inherited entry gives the owner each file written there to read.
          (lib.concatMapStrings (owner: ''
            if [ ! -d ${secrets}/${owner} ]; then
              /usr/bin/install -d -o root -g wheel -m 0700 ${secrets}/${owner}
              /bin/chmod +a "user:${owner} allow list,search" ${secrets}/${owner}
              /bin/chmod +a "user:${owner} allow read,file_inherit,only_inherit" ${secrets}/${owner}
            fi
          '') owners)
          (lib.mkAfter ''
            exec ${kernel}
          '')
        ];
        # nix and the `shell` component's `sshd`, before launchd's own PATH.
        path = [
          config.nix.package
          pkgs.openssh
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
