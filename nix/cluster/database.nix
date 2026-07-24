# The cluster's relational service (postgres), loopback-bound on the host the
# cluster names; 012-member fronts it on the database ALPN at home, and the
# runtime host on app members dials that ALPN over the mesh — no loopback
# carry anywhere. Single node, default package — the bare fact that postgres
# exists here and persists.
{
  lib,
  config,
  ...
}:
let
  database = config.cluster.database or null;
in
lib.mkIf (database != null && lib.elem config.networking.hostName database.hosts) {
  # The nixpkgs module owns the unit name; the alias answers to the 012-
  # role every other service carries, without forking the module.
  systemd.services.postgresql.aliases = [ "012-database.service" ];
  # The module default already listens on 127.0.0.1:5432 only; no TCP leaves
  # loopback, so the mesh is the sole path in.
  services.postgresql.enable = true;
}
