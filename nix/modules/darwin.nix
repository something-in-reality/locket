# A Mac's kernel: `locket kernel`, the host's one locket process, the launchd daemon `locket`
# running as root, started at boot and again whenever it exits. Its credential is `locket` in
# /Library/Application Support/locket, its state directory `state` beside it, its cache directory
# /Library/Caches/locket; each activation creates the directories, readable by root alone. Its
# standard error is /Library/Logs/locket.log.
#
# It runs as root: the `nix-darwin` component activates the host's system through `proc`.
#
# launchd runs the launcher, which runs the kernel as its child. The launcher is then the
# responsible process of everything the kernel starts, an activation among them, so macOS's
# privacy permissions (TCC) are granted to the launcher: Full Disk Access, which nix-darwin's
# activation needs to update /Applications/Nix Apps outside a graphical session. A permission
# names its program by path and by the hash of its code, and the launcher changes with neither
# locket nor the locket's nixpkgs, so the permission is granted once.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  support = "/Library/Application Support/locket";
  cache = "/Library/Caches/locket";
in
{
  system.activationScripts.preActivation.text = ''
    install -d -m 0700 "${support}" "${support}/state" "${cache}"
  '';

  launchd.daemons.locket = {
    command = lib.escapeShellArgs [
      (lib.getExe packages.launcher)
      (lib.getExe packages.kernel)
      "kernel"
      "--credential"
      "${support}/locket"
      "--state"
      "${support}/state"
      "--cache"
      cache
    ];
    # nix, which `proc` runs by name, before launchd's own PATH.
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
}
