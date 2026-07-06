# palmd: consumes deploy instructions from the log and switches the system.
# On the builder host it also consumes build instructions — one daemon, the
# role a cluster fact.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  addrs = import ./addrs.nix;
  builder = config.cluster.builder or null == config.networking.hostName;
  # The push credential is a delivered secret; the client config that carries
  # it is rendered fresh each start, on tmpfs.
  atticConfig = pkgs.writeShellScript "palmd-attic-config" ''
    umask 077
    mkdir -p /run/palmd/attic
    printf 'default-server = "local"\n[servers.local]\nendpoint = "http://%s"\ntoken = "%s"\n' \
      "${addrs.cache}" "$(cat /var/lib/secrets/attic-push.token)" \
      > /run/palmd/attic/config.toml
  '';
in
{
  # Root, no sandbox: palmd's whole job is switching the system. Its log
  # connection is resilient, so no ordering on irohd or the broker.
  systemd.services.palmd = {
    description = "012 pull daemon";
    wantedBy = [ "multi-user.target" ];
    path = [
      pkgs.nix
      config.nix.package
    ]
    ++ lib.optional builder pkgs.attic-client;
    environment = lib.optionalAttrs builder {
      PALMD_BUILD = "1";
      XDG_CONFIG_HOME = "/run/palmd";
    };
    serviceConfig = {
      ExecStart = "${pkgs.palmd}/bin/palmd";
      Restart = "on-failure";
      RestartSec = 5;
    }
    // lib.optionalAttrs builder {
      ExecStartPre = "${atticConfig}";
      RuntimeDirectory = "palmd";
    };
  };
}
