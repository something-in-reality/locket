# A Mac's kernel: `locket kernel`, the host's one locket process, the launchd daemon `locket`
# running as root, started at boot and again whenever it exits, with the users users.nix states. Its credential is `locket` in
# /Library/Application Support/locket, its state directory `state` beside it; each activation
# creates both, readable by root alone. Its standard error is /Library/Logs/locket.log.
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
  output = "/var/log/locket";
in
{
  imports = [ (import ./users.nix { class = "darwin"; }) ];

  system.activationScripts.preActivation.text = ''
    install -d -m 0700 "${support}" "${support}/state" "${output}"
  '';

  launchd.daemons.locket = {
    command = lib.escapeShellArgs [
      launcher
      (lib.getExe packages.kernel)
      "kernel"
      "--credential"
      "${support}/locket"
      "--state"
      "${support}/state"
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
