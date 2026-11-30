# services.belmont on darwin: the host's one belmont process, a root launchd daemon.
#
# ../belmont.nix holds the options. The daemon `belmont`, labelled `org.nixos.belmont`, runs the
# process at load and again whenever it exits, and launchd stops it with SIGTERM. Its `--config`
# is the `process` table as TOML, as on NixOS, so a change to anything else of the host leaves the
# plist unchanged; nix-darwin reloads a daemon whose plist changes, and a switch otherwise reloads
# the process with SIGHUP. The process reads its credential from /etc/belmont/credential, keeps its
# state in /var/lib/belmont, opens the host's secrets below `secrets`' directory on a RAM disk, and
# writes its log to /var/log/belmont.log, sshd's among it. exec needs nothing of the composition on
# darwin: sshd's privilege separation user `sshd` is macOS's `_sshd`, and its chroot /var/empty.
# guests.nix holds the guests the host runs.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };

  # belmont, whose `daemon` is the host process.
  package = pkgs.belmont;
in
{
  imports = [
    ../belmont.nix
    ./guests.nix
  ];

  config = lib.mkIf cfg.enable {
    # The belmont the system carries, which a host that switches to the system reads from its
    # toplevel: it records the switch at the version this belmont reads.
    environment.etc."belmont/version".text = package.version;

    launchd.daemons.belmont = {
      command = lib.escapeShellArgs [
        (lib.getExe' package "belmont")
        "daemon"
        "--config"
        (toml.generate "belmont.toml" cfg.process)
        "--secrets"
        cfg.secrets
      ];
      # nix-env for the switch's system profile; launchctl, hdiutil, newfs_hfs and mount from
      # macOS's own directories.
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
        StandardErrorPath = "/var/log/belmont.log";
        # The blob store keeps a file open per blob it writes; nix-darwin's nix-daemon raises its
        # own soft limit alike.
        SoftResourceLimits.NumberOfFiles = 524288;
      };
    };
  };
}
