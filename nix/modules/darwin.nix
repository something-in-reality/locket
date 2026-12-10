# A Mac's kernel: `locket-kernel`, the host's one locket process, the launchd daemon `locket`
# running as root with the umask 077, started at boot and again whenever it exits. Its credential
# is `locket` in /Library/Application Support/locket, its state directory `state` beside it; each
# activation creates both, mode 0711, and the kernel's umask makes each file it writes root's
# alone. Its standard error is /Library/Logs/locket.log.
#
# /run/secrets, root's and listed by root alone, is the directory the `secrets` component writes
# the host's opened settings into (secrets.nix). /run is nix-darwin's link to /private/var/run,
# which macOS clears at boot, so the daemon makes the directory at each start, before the kernel,
# and each user's below it, root's, whose inherited entry gives the user each file written there to
# read. A daemon of `locket.secrets.services` reads /run/secrets/<name> as root; the launchd daemon
# `locket-secrets-<unit>` watches its files and restarts it (`launchctl kickstart -k`) each time one
# is written, or starts it where it does not run. A unit that is no launchd daemon is refused.
#
# Each user's managed files are hjem's: a file of the user's home that lib.outputs places. A
# managed file replaces a file already at its path.
#
# It runs as root: the `nix-darwin` component switches the host's system through `proc`, by `nix`,
# `nix-env`, `readlink` and `launchctl`, each from the daemon's PATH. It sets the profile and starts
# the launchd job `locket-activate` (`org.nixos.locket-activate`), which runs the profile's
# `activate` apart from the kernel, so an activation that reloads the daemon `locket` runs to its
# end. The job writes its standard output and error to /var/log/locket/activate.log, which the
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
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  launcher = lib.getExe packages.launcher;
  support = "/Library/Application Support/locket";
  secrets = "/run/secrets";
  output = "/var/log/locket";

  # The names each daemon reads, by daemon.
  readers = lib.filterAttrs (_: names: names != [ ]) (
    lib.mapAttrs (_: lib.attrNames) config.locket.secrets.services
  );

  # The host's people, each a user whose home is below /Users (secrets.nix).
  people = lib.attrNames config.locket.requirements.secrets.users;

  # The kernel, as the launcher runs it.
  kernel = lib.escapeShellArgs [
    launcher
    (lib.getExe packages.kernel)
    "--credential"
    "${support}/locket"
    "--state"
    "${support}/state"
    "--port"
    (toString config.locket.port)
  ];

  # Each daemon's restart: started each time a file it reads is written, it restarts the daemon,
  # or starts it where it does not run.
  restarts = {
    launchd.daemons = lib.mapAttrs' (
      unit: names:
      lib.nameValuePair "locket-secrets-${unit}" {
        command = "/bin/launchctl kickstart -k ${lib.escapeShellArg "system/${config.launchd.daemons.${unit}.serviceConfig.Label}"}";
        serviceConfig = {
          WatchPaths = map (name: "${secrets}/${name}") names;
          RunAtLoad = false;
          KeepAlive = false;
        };
      }
    ) readers;
  };
in
{
  imports = [
    ./common.nix
    self.inputs.hjem.darwinModules.default
    restarts
  ];

  hjem.clobberByDefault = true;

  assertions = map (unit: {
    assertion = config.launchd.daemons ? ${unit};
    message = "`locket.secrets.services.${unit}` names `${unit}`, which is no launchd daemon of the host";
  }) (lib.attrNames readers);

  # The support and state directories are searched by every user, as a user's sshd reads the
  # authorized key under the state directory; what the kernel writes there is its own alone.
  system.activationScripts.preActivation.text = ''
    install -d -m 0711 "${support}" "${support}/state"
    install -d -m 0700 "${output}"
  '';

  launchd.daemons.locket = {
    script = lib.mkMerge [
      (lib.mkBefore ''
        /usr/bin/install -d -o root -g wheel -m 0711 ${secrets}
      '')
      # Each user's directory, root's, made where it is absent, which the user lists, and whose
      # inherited entry gives the user each file written there to read.
      (lib.concatMapStrings (user: ''
        if [ ! -d ${secrets}/${user} ]; then
          /usr/bin/install -d -o root -g wheel -m 0700 ${secrets}/${user}
          /bin/chmod +a "user:${user} allow list,search" ${secrets}/${user}
          /bin/chmod +a "user:${user} allow read,file_inherit,only_inherit" ${secrets}/${user}
        fi
      '') people)
      (lib.mkAfter ''
        exec ${kernel}
      '')
    ];
    # nix and nix-env, before launchd's own PATH.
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
}
