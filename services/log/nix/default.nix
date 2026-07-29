# belmont-log: the cluster's log, bound to loopback on the host the cluster names.
# belmont-nixos fronts it on the log ALPN, so every other member reaches it over
# the mesh. Palm selects this module for that host, so it carries no guard
# asking whether it is one — and no options: placement is the composer's, and
# the log has no knobs of its own.
{ pkgs, ... }:
{
  # The log is durable truth, so its data directory is the one thing here that
  # cannot be re-derived. DynamicUser puts StateDirectory under /var/lib/private.
  belmont.persist = [ "/var/lib/private/belmont-log" ];

  systemd.services."belmont-log" = {
    description = "belmont log";
    wantedBy = [ "multi-user.target" ];
    environment = {
      # belmont_log::LOCAL, in its other expression. The two live one
      # directory apart so drift is a same-directory omission.
      IGGY_TCP_ADDRESS = "127.0.0.1:8012";
      IGGY_TCP_ENABLED = "true";
      IGGY_HTTP_ENABLED = "false";
      IGGY_QUIC_ENABLED = "false";
      # The websocket listener binds a fixed port and its failure is a
      # critical-task abort that takes metadata init down with it. Nothing
      # speaks it here.
      IGGY_WEBSOCKET_ENABLED = "false";
      IGGY_SYSTEM_PATH = "/var/lib/belmont-log";
      # The root credential rides the env file below as a username+password
      # pair — iggy refuses one without the other, so the unit itself names
      # neither and a broker without the file runs on its stock root.
    };
    serviceConfig = {
      ExecStart = "${pkgs.iggy-server}/bin/iggy-server";
      # The root credential: a seed-derived leaf. Optional (`-`) because a
      # broker nobody has provisioned runs on its stock root — the same
      # fallback the client keeps (services/log/src/client.rs) — which is
      # what a genesis host boots on before any secret can exist.
      EnvironmentFile = "-/var/lib/secrets/log-env";
      DynamicUser = true;
      StateDirectory = "belmont-log";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
