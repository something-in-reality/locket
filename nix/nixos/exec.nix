# The sessions exec attaches to, one shpool daemon per user, on every host that runs belmont.
#
# Each user the host's process runs exec as, and root, gets `shpool@<user>.socket`, listening at
# <user>/shpool.socket below `services.belmont.sessions`, which starts `shpool@<user>.service` as
# that user on the first request. Every shpool command names that socket with `--socket`. The daemon's environment is
# systemd's for a service of `User=<user>`, and its settings are /etc/shpool/config.toml; the
# shells it starts get the environment shpool derives from the user's passwd entry and settings.
# The daemon's unit keeps running across a switch, so a deploy and a restart of belmont leave
# sessions running. belmont.service, which serves exec, gets `shpool` and util-linux's `runuser`
# on its PATH.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  shpool = pkgs.callPackage ./shpool.nix { };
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
      # systemd alone starts daemons.
      nodaemonize = true;
      # NixOS's system PATH, which a session's shell starts with before its profile extends it.
      initial_path = "/run/wrappers/bin:/run/current-system/sw/bin";
    };

    systemd.sockets = {
      "shpool@" = {
        description = "shpool's socket for %i";
        socketConfig = {
          ListenStream = socket "%i";
          SocketUser = "%i";
          SocketMode = "0600";
        };
      };
    }
    # Each user's socket starts with sockets.target.
    // lib.listToAttrs (
      map (
        user:
        lib.nameValuePair "shpool@${user}" {
          wantedBy = [ "sockets.target" ];
          overrideStrategy = "asDropin";
        }
      ) users
    );

    systemd.services."shpool@" = {
      description = "shpool, holding %i's terminal sessions";
      restartIfChanged = false;
      serviceConfig = {
        User = "%i";
        ExecStart = "${lib.getExe shpool} --socket ${socket "%i"} daemon";
        # upstream's own unit: the shells get SIGHUP, and the daemon has two seconds to stop.
        KillMode = "mixed";
        SendSIGHUP = true;
        TimeoutStopSec = "2s";
      };
    };

    # Each user's socket directory, which the daemon binds its events socket in.
    systemd.tmpfiles.settings."10-shpool" = lib.listToAttrs (
      map (
        user:
        lib.nameValuePair (directory user) {
          d = {
            inherit user;
            mode = "0700";
          };
        }
      ) users
    );

    systemd.services.belmont.path = [
      shpool
      pkgs.util-linux
    ];
  };
}
