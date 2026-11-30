# The sessions exec attaches to, one shpool daemon per user, on a darwin host that runs belmont.
#
# Each user the host's process runs exec as, and root, gets the launchd daemon `shpool-<user>`,
# labelled `org.nixos.shpool-<user>`, which runs shpool as that user at load and again whenever it
# exits, listening at <user>/shpool.socket below `services.belmont.sessions`. The directories are
# on disk below /var/lib, since /run is cleared at boot and nix-darwin's activation runs at a switch
# alone; activation creates each before launchd loads its daemon. The daemon's settings are
# /etc/shpool/config.toml, and the shells it starts get the environment shpool derives from the
# user's passwd entry and settings. A `/bin/sh -l` reads /etc/profile, which sources /etc/bashrc,
# where nix-darwin's bash module sets the system's environment. The belmont daemon, which serves
# exec, gets `shpool` on its PATH.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  shpool = pkgs.callPackage ../shpool.nix { };
  toml = pkgs.formats.toml { };
  users = lib.unique (cfg.process.users ++ [ "root" ]);
  directory = user: "${cfg.sessions}/${user}";
  socket = user: "${directory user}/shpool.socket";
in
{
  config = lib.mkIf cfg.enable {
    environment.etc."shpool/config.toml".source = toml.generate "shpool.toml" {
      # The terminal shows the shell as it draws itself.
      prompt_prefix = "";
      motd = "never";
      # Every byte the client types reaches the shell; a client detaches by leaving.
      keybinding = [ ];
      # launchd alone starts daemons.
      nodaemonize = true;
      # The system's packages and macOS's own directories, which a session's shell starts with
      # before its profile extends it.
      initial_path = "/run/current-system/sw/bin:/usr/bin:/bin:/usr/sbin:/sbin";
    };

    # The system's environment in /etc/bashrc, which a login shell of /bin/sh reads.
    programs.bash.enable = true;

    system.activationScripts.extraActivation.text = ''
      install -d -m 0755 -o root -g wheel ${cfg.sessions}
    ''
    + lib.concatMapStrings (user: ''
      install -d -m 0700 -o ${user} ${directory user}
    '') users;

    launchd.daemons =
      lib.listToAttrs (
        map (
          user:
          lib.nameValuePair "shpool-${user}" {
            command = lib.escapeShellArgs [
              (lib.getExe shpool)
              "--socket"
              (socket user)
              "daemon"
            ];
            serviceConfig = {
              UserName = user;
              RunAtLoad = true;
              KeepAlive = true;
            };
          }
        ) users
      )
      // {
        belmont.path = [ shpool ];
      };
  };
}
