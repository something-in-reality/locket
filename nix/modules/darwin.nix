# A Mac's kernel: `locketd`, the host's one locket process, the launchd daemon `locket` running as
# root with the umask 077, started at boot and again whenever it exits. Its credential is `locket`
# in /Library/Application Support/locket, its state directory `state` beside it; each activation
# creates both, mode 0711, and the kernel's umask makes each file it writes root's alone. Its
# standard error is /Library/Logs/locket.log.
#
# The `secrets` component writes each file of `locket.secrets` at its path below /run/secrets,
# root's and listed by root alone. /run is nix-darwin's link to /private/var/run, which macOS
# clears at boot, so the daemon makes the directory at each start, before the kernel, and each
# owner's below it, root's, whose inherited entry gives the owner each file written there to read.
# A daemon that names one of those paths in its `WatchPaths` reads it, and the daemon
# `locket-secrets-<daemon>` restarts it (`launchctl kickstart -k`) each time one is written, or
# starts it where it does not run.
#
# Each user's managed files are hjem's, which replace a file already at their paths.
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
#
# The `hypervisor` component writes the Mac's guests in `guests` below the support directory:
# each host whose machine is a guest of this Mac, `locket.guests`, is its hypervisor's file
# `<host>.toml` and its directory `<host>/`. Each activation makes the directory, root's; where the
# Mac has guests, its one inherited entry gives `system.primaryUser`, who runs the hypervisor, what
# the hypervisor needs of each file and directory the kernel writes there. Each guest is the
# primary user's launchd agent `hypervisor-<host>`, which runs `hypervisor run <host>.toml` from
# the app in the user's ~/Applications once the guest's disk exists, and again whenever it exits.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  launcher = lib.getExe packages.launcher;
  support = "/Library/Application Support/locket";
  secrets = "/run/secrets";
  output = "/var/log/locket";

  # The guests' directory, as `components/hypervisor/component.toml` states it, and the
  # hypervisor the primary user installs.
  guests = "${support}/guests";
  hypervisor = "${config.system.primaryUserHome}/Applications/Hypervisor.app/Contents/MacOS/hypervisor";

  paths = lib.mapAttrsToList (_: secret: secret.path) config.locket.secrets;
  owners = lib.unique (
    lib.filter (owner: owner != null) (
      lib.mapAttrsToList (_: secret: secret.owner) config.locket.secrets
    )
  );

  # The paths of `locket.secrets` each daemon reads, by daemon.
  readers = lib.filterAttrs (_: read: read != [ ]) (
    lib.mapAttrs (
      _: daemon:
      lib.filter (path: lib.elem path paths) (lib.defaultTo [ ] daemon.serviceConfig.WatchPaths)
    ) config.launchd.daemons
  );

  # The kernel, as the launcher runs it.
  kernel = lib.escapeShellArgs [
    launcher
    (lib.getExe' packages.default "locketd")
    "--credential"
    "${support}/locket"
    "--state"
    "${support}/state"
    "--port"
    (toString config.locket.port)
  ];
in
{
  imports = [
    ./common.nix
    self.inputs.hjem.darwinModules.default
  ];

  options.locket.guests = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    default = [ ];
    description = "The hosts whose machine is a guest of this Mac, as the locket's file states them: `machine = { hypervisor = { account = \"<this host>\" } }`.";
  };

  config = {
    hjem.clobberByDefault = true;

    # Each reader's restart, started each time a file it reads is written.
    environment.launchDaemons = lib.mapAttrs' (
      daemon: read:
      let
        label = "org.nixos.locket-secrets-${daemon}";
      in
      lib.nameValuePair "${label}.plist" {
        text = lib.generators.toPlist { escape = true; } {
          Label = label;
          ProgramArguments = [
            "/bin/launchctl"
            "kickstart"
            "-k"
            "system/${config.launchd.daemons.${daemon}.serviceConfig.Label}"
          ];
          WatchPaths = read;
          RunAtLoad = false;
          KeepAlive = false;
        };
      }
    ) readers;

    # The support and state directories are searched by every user, as a user's sshd reads the
    # authorized key under the state directory; what the kernel writes there is its own alone.
    system.activationScripts.preActivation.text = ''
      install -d -m 0711 "${support}" "${support}/state"
      install -d -m 0700 "${output}"
      install -d -o root -g wheel -m 0700 "${guests}"
    ''
    + lib.optionalString (config.locket.guests != [ ]) ''
      /bin/chmod -N "${guests}"
      /bin/chmod +a "user:${config.system.primaryUser} allow list,search,add_file,add_subdirectory,delete_child,read,write,append,delete,readattr,writeattr,readextattr,writeextattr,readsecurity,file_inherit,directory_inherit" "${guests}"
    '';

    # Each guest's agent, in the primary user's session.
    launchd.user.agents = lib.listToAttrs (
      map (
        guest:
        lib.nameValuePair "hypervisor-${guest}" {
          serviceConfig = {
            ProgramArguments = [
              hypervisor
              "run"
              "${guests}/${guest}.toml"
            ];
            RunAtLoad = true;
            # launchd starts the agent once the guest's disk exists, and again whenever it exits.
            KeepAlive.PathState."${guests}/${guest}/disk.raw" = true;
            # launchd's longest wait from SIGTERM to SIGKILL; the hypervisor stops within 50 s.
            ExitTimeOut = 60;
            # Without a process type launchd throttles the agent's CPU and I/O.
            ProcessType = "Interactive";
            StandardErrorPath = "${guests}/${guest}/hypervisor.log";
          };
        }
      ) config.locket.guests
    );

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
  };
}
