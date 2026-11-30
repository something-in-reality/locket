# services.belmont on darwin: the host's one belmont process, a root launchd daemon.
#
# ../belmont.nix holds the options. The daemon `belmont`, labelled `org.nixos.belmont`, runs the
# process at load and again whenever it exits, and launchd stops it with SIGTERM. Its `--config`
# is the `process` table as TOML, as on NixOS, so a change to anything else of the host leaves the
# plist unchanged; nix-darwin reloads a daemon whose plist changes, and a switch otherwise reloads
# the process with SIGHUP. The process reads its credential from /etc/belmont/credential, keeps its
# state in /var/lib/belmont, opens the host's secrets below `secrets`' directory on a RAM disk, and
# writes its log to /var/log/belmont.log. exec.nix holds the sessions of the users the process runs
# exec as, and guests.nix the guests the host runs.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  toml = pkgs.formats.toml { };

  # The host process's package and the program in it.
  package = pkgs.belmont-host;
  program = lib.getExe' package "belmont-host";
in
{
  imports = [
    ../belmont.nix
    ./exec.nix
    ./guests.nix
  ];

  config = lib.mkIf cfg.enable {
    # On disk, since /run is cleared at boot; exec.nix's activation creates each user's directory.
    services.belmont.sessions = "/var/lib/shpool";

    # The belmont the system carries, which a host that switches to the system reads from its
    # toplevel: it records the switch at the version this belmont reads.
    environment.etc."belmont/version".text = package.version;

    launchd.daemons.belmont = {
      command = lib.escapeShellArgs [
        program
        "serve"
        "--config"
        (toml.generate "belmont.toml" cfg.process)
        "--secrets"
        cfg.secrets
        "--sessions"
        cfg.sessions
      ];
      # nix-env for the switch's system profile; launchctl, hdiutil, newfs_hfs and mount from
      # macOS's own directories; and sudo, which exec runs another user's program through.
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
