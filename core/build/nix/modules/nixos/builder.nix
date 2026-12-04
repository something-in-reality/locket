# The unit `builder` on NixOS: `locket-builder` as a systemd service of its own user. The base
# system, which composes no host, runs it: a host booted from the base image builds its own system
# once the newest `Declaration` names it a builder, and waits to be admitted until then.
{ config, lib, ... }:
let
  cfg = config.locket.builder;
in
{
  config = lib.mkMerge [
    { locket.builder.enable = lib.mkIf (config.locket.name == null) true; }
    (lib.mkIf cfg.enable {
      users.users.locket-builder = {
        isSystemUser = true;
        group = "locket-builder";
      };
      users.groups.locket-builder = { };
      # The builder adds each job's derivation closure to the store with AddToStoreNar, its content
      # and signatures as given, which the nix daemon takes from a trusted user alone; a trusted user
      # is also an allowed one.
      nix.settings.trusted-users = [ "locket-builder" ];
      systemd.services.locket-builder = {
        description = "locket's builder";
        wantedBy = [ "multi-user.target" ];
        after = [ "network.target" ];
        startLimitIntervalSec = 0;
        # `nix config show`, which reads the `max-jobs` that bounds the jobs it runs at once.
        path = [ config.nix.package ];
        serviceConfig = {
          ExecStart = lib.getExe' cfg.package "locket-builder";
          User = "locket-builder";
          Group = "locket-builder";
          # The builder's blob store, and the running job's log and out-links.
          StateDirectory = "locket-builder";
          Restart = "always";
          RestartSec = "5s";
        };
      };
    })
  ];
}
