# The builder host builds every member's closure, so it emulates every
# system in the lock that isn't its own — a fact derived from the roster,
# never declared.
{
  lib,
  config,
  ...
}:
let
  own = config.nixpkgs.hostPlatform.system;
  foreign = lib.unique (
    lib.filter (s: s != own) (lib.mapAttrsToList (_: host: host.system) config.cluster.hosts)
  );
in
lib.mkIf (config.cluster.builder.host or null == config.networking.hostName) {
  boot.binfmt.emulatedSystems = foreign;
}
