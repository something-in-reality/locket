# A Mac's kernel: `locket-kernel`, the host's one locket process, the launchd daemon `locket`
# running as root with the umask 077, started at boot and again whenever it exits. Its credential
# is `locket` in /Library/Application Support/locket, its state directory `state` beside it; each
# activation creates both, mode 0711, and the kernel's umask makes each file it writes root's
# alone. Its standard error is /Library/Logs/locket.log.
#
# /run/secrets, root's and listed by root alone, is the directory the `secrets` component writes
# the host's opened settings into. /run is nix-darwin's link to /private/var/run, which macOS
# clears at boot, so the daemon makes the directory at each start, before the kernel; a module of
# a locket's host adds what it makes below it (secrets.nix).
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
in
{
  imports = [ ./endpoint.nix ];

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
