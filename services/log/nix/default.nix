# belmont-log: the cluster's log, bound to loopback on the host the cluster names.
# belmont-nixos fronts it on the log ALPN, so every other member reaches it over
# the mesh. Palm selects this module for that host, so it carries no guard
# asking whether it is one — and no options: placement is the composer's, and
# the log has no knobs of its own.
{ pkgs, ... }:
let
  # Where the broker binds and the name systemd hands the credential under:
  # protocol/machine.json is the one copy, and protocol::machine pins the
  # client's own constants to it, so this unit and the programs on either end
  # of it cannot drift apart.
  machine = builtins.fromJSON (builtins.readFile ../../../protocol/machine.json);
  # Where the broker's root account is rendered: tmpfs, root-only, rewritten
  # at every boot from this host's credential. The manager reads it — never
  # the broker's dynamic user — so 0400 root is what it needs to be.
  env = "/run/belmont-log/env";
in
{
  # The log is durable truth, so its data directory is the one thing here that
  # cannot be re-derived. DynamicUser puts StateDirectory under /var/lib/private.
  belmont.persist = [ "/var/lib/private/belmont-log" ];

  # The broker's root credential, derived from this host's own root: the log
  # host is the one machine that can compute it, and the seed-holder is the
  # one operator. Its own unit, because systemd reads EnvironmentFile= before
  # a unit's first Exec — a file the broker rendered could never be a file
  # the broker reads.
  systemd.services."belmont-log-credential" = {
    description = "belmont log: render the broker's root credential";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${pkgs.belmont-log-credential}/bin/belmont-log-credential ${env}";
      # The credential's name, from the document above — the same read the
      # daemon and the secrets opener make.
      LoadCredentialEncrypted = machine.credential;
    };
  };

  systemd.services."belmont-log" = {
    description = "belmont log";
    wantedBy = [ "multi-user.target" ];
    # The broker starts under its rendered account or not at all.
    requires = [ "belmont-log-credential.service" ];
    after = [ "belmont-log-credential.service" ];
    environment = {
      # Where the client dials it (`belmont_log::LOCAL`), from the document
      # above.
      IGGY_TCP_ADDRESS = machine.log;
      IGGY_TCP_ENABLED = "true";
      IGGY_HTTP_ENABLED = "false";
      IGGY_QUIC_ENABLED = "false";
      # The websocket listener binds a fixed port and its failure is a
      # critical-task abort that takes metadata init down with it. Nothing
      # speaks it here.
      IGGY_WEBSOCKET_ENABLED = "false";
      IGGY_SYSTEM_PATH = "/var/lib/belmont-log";
      # The root account rides the env file below as a username+password
      # pair — iggy refuses one without the other, so the unit itself names
      # neither.
    };
    serviceConfig = {
      ExecStart = "${pkgs.iggy-server}/bin/iggy-server";
      # The root account, derived: required, because the file is one the
      # unit above always writes and a broker on its stock credential is one
      # no member could reach.
      EnvironmentFile = env;
      DynamicUser = true;
      StateDirectory = "belmont-log";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
