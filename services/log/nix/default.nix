# belmont-log: the cluster's log, bound to loopback on the host the cluster names.
# belmont-nixos fronts it on the log ALPN, so every other host reaches it over
# the mesh. The composer selects this module for that host, so it carries no
# guard asking whether it is one, and no options: placement is the composer's,
# and the log has no knobs of its own.
{ pkgs, ... }:
let
  # Where the broker binds, the name systemd hands the credential under, and
  # the environment its account travels in: protocol/machine.json is the one
  # copy, protocol::Machine renders it, and a pinning test holds the two
  # together, so this unit and the programs on either end of it cannot drift
  # apart.
  machine = builtins.fromJSON (builtins.readFile ../../../protocol/machine.json);
  # Where the broker's account is written: tmpfs, root-only, generated afresh
  # at every boot. The manager reads it, never the broker's dynamic user, so
  # 0400 root is what it needs to be.
  env = "/run/belmont-log/env";
  # The account, generated. It is unit-local: the broker starts under it, the
  # daemon beside it dials loopback with it, and the daemon's mesh front logs
  # carried streams in with it. Nothing off this host ever holds it, so it is
  # drawn from the kernel rather than derived from anything.
  generate = pkgs.writeShellScript "belmont-log-credential" ''
    set -eu
    # The file is created under the umask and narrowed before it is read, so
    # it never sits at a mode wider than the one it is meant to have.
    umask 077
    ${pkgs.coreutils}/bin/printf '${machine.broker-user}=%s\n${machine.broker-credential}=%s\n' \
      iggy "$(${pkgs.coreutils}/bin/head -c 32 /dev/urandom \
              | ${pkgs.coreutils}/bin/od -An -tx1 | ${pkgs.coreutils}/bin/tr -d ' \n')" \
      > ${env}
    ${pkgs.coreutils}/bin/chmod 0400 ${env}
  '';
in
{
  # The log is durable truth, so its data directory is the only state here that
  # cannot be re-derived. DynamicUser puts StateDirectory under /var/lib/private.
  #
  # A schema break is therefore an operational step. `belmont.v1` retires a
  # field number rather than reusing it, so a reader skips what it predates,
  # but a record written under a field whose meaning has since moved is a
  # record no belmont may read. Wipe the directory before landing one:
  #
  #   systemctl stop belmont-log
  #   rm -rf /var/lib/private/belmont-log
  #   systemctl start belmont-log
  #
  # Every reader replays from the head and commits no position, so the cluster
  # re-derives what it lost and the builder republishes on its next poll.
  # `PathInfo.blob` moving from field 8 to field 9 is such a break: the log
  # this belmont reads must have been wiped since the belmont before it.
  #
  # The `output` topic is retired. Nothing creates it and nothing reads it, so
  # a broker that predates this belmont holds it with its records and its disk
  # until the same wipe reclaims them.
  belmont.persist = [ "/var/lib/private/belmont-log" ];

  # The broker's account, generated at start. Its own unit, because systemd
  # reads EnvironmentFile= before a unit's first Exec: a file the broker
  # rendered could never be a file the broker reads, and the same holds for
  # the daemon beside it.
  systemd.services."belmont-log-credential" = {
    description = "belmont log: generate the broker's account";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      RuntimeDirectory = "belmont-log";
      RuntimeDirectoryMode = "0700";
      # The directory outlives this oneshot: the broker and the daemon read
      # the file it holds for as long as they run.
      RuntimeDirectoryPreserve = true;
      ExecStart = generate;
    };
  };

  systemd.services."belmont-log" = {
    description = "belmont log";
    wantedBy = [ "multi-user.target" ];
    # The broker starts under its generated account or not at all.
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
      # uses it here.
      IGGY_WEBSOCKET_ENABLED = "false";
      IGGY_SYSTEM_PATH = "/var/lib/belmont-log";
      # Durability: an acknowledged append is on disk before the broker
      # answers. The shipped defaults hold a partition in memory until 1024
      # records, 1.05 MB or the 30s message saver reaches it, so an ungraceful
      # stop loses every record inside that window and the readers that had
      # folded them come back to a log that rewound below them. belmont's
      # write pattern is a handful of records per deploy plus one batched
      # append per closure, which is one fsync each.
      IGGY_SYSTEM_PARTITION_ENFORCE_FSYNC = "true";
      IGGY_SYSTEM_PARTITION_MESSAGES_REQUIRED_TO_SAVE = "1";
      # The root account is passed in the env file below as a username+password
      # pair; iggy refuses one without the other, so the unit itself names
      # neither.
    };
    serviceConfig = {
      ExecStart = "${pkgs.iggy-server}/bin/iggy-server";
      EnvironmentFile = env;
      DynamicUser = true;
      StateDirectory = "belmont-log";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };

  # The daemon on this host reads the same account: it dials the broker on
  # loopback and its mesh front logs every carried stream in
  # (`belmont_log::Account::from_env`).
  systemd.services."belmont-nixos" = {
    requires = [ "belmont-log-credential.service" ];
    after = [ "belmont-log-credential.service" ];
    serviceConfig.EnvironmentFile = env;
  };
}
