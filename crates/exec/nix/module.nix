# services.belmont.exec: the sessions exec attaches to, one shpool daemon per user.
#
# Each user the host declares, and root, gets `shpool@<user>.socket`, listening at
# /run/shpool/<user>/shpool/shpool.socket, which starts `shpool@<user>.service` as that user on
# the first request. The daemon's XDG_RUNTIME_DIR is /run/shpool/<user>, the directory exec's
# server reaches it through, and its settings are /etc/shpool/config.toml. The daemon's unit is
# left running across a switch, so a deploy and a restart of belmont leave sessions alone. The
# unit serving exec, belmont.service, gets `shpool` and util-linux's `runuser` on its PATH.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont.exec;
  shpool = pkgs.callPackage ./shpool.nix { };
  toml = pkgs.formats.toml { };
  users = lib.unique (cfg.users ++ [ "root" ]);
  runtime = user: "/run/shpool/${user}";
in
{
  options.services.belmont.exec = {
    enable = lib.mkEnableOption "the shpool daemons and programs exec runs";
    users = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "The unix users the host declares, whose sessions exec holds; root's are held too.";
    };
  };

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
          ListenStream = "${runtime "%i"}/shpool/shpool.socket";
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
      environment.XDG_RUNTIME_DIR = runtime "%i";
      serviceConfig = {
        User = "%i";
        ExecStart = "${lib.getExe shpool} daemon";
        # upstream's own unit: the shells get SIGHUP, and the daemon has two seconds to stop.
        KillMode = "mixed";
        SendSIGHUP = true;
        TimeoutStopSec = "2s";
      };
    };

    # Each user's runtime directory, which the daemon binds its events socket in.
    systemd.tmpfiles.settings."10-shpool" = lib.listToAttrs (
      lib.concatMap (
        user:
        map
          (
            path:
            lib.nameValuePair path {
              d = {
                inherit user;
                mode = "0700";
              };
            }
          )
          [
            (runtime user)
            "${runtime user}/shpool"
          ]
      ) users
    );

    systemd.services.belmont.path = [
      shpool
      pkgs.util-linux
    ];
  };
}
