# 012-palm-daemon: consumes deploy instructions from the log and switches the
# system. On the builder host it also consumes build instructions and builds
# every member's closure — one daemon, the role a cluster fact.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  builder =
    config.cluster.builder or null != null
    && lib.elem config.networking.hostName config.cluster.builder.hosts;
in
{
  # Every member trusts the cluster's closure signing key — a lock fact,
  # minted by the builder at build, verified by nix at substitution.
  nix.settings.trusted-public-keys = lib.optional (
    config.cluster.signing_key or null != null
  ) config.cluster.signing_key;

  # Root, no sandbox: its whole job is switching the system. Its log
  # connection is resilient, so no ordering on the network or the broker.
  systemd.services."012-palm-daemon" = {
    description = "012 host agent";
    wantedBy = [ "multi-user.target" ];
    path = [
      pkgs.nix
      config.nix.package
    ];
    environment =
      lib.optionalAttrs builder {
        PALM_DAEMON_BUILD = "1";
      }
      # The lock-distributed trust for pushed secrets: bundles that don't
      # verify against it are refused before a byte is parsed.
      // lib.optionalAttrs (config.cluster.deliver_key or null != null) {
        PALM_DELIVER_KEY = config.cluster.deliver_key;
      };
    serviceConfig = {
      ExecStart = "${pkgs.palm-daemon}/bin/012-palm-daemon";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
