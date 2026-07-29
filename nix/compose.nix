# The one interpreter: lock → nixosConfigurations. palm injects the feature
# tree's store path into the pin; fetchTree verifies it.
{
  lib,
  nixpkgs,
  impermanence,
  lock,
  # The plane's own binaries for a system; compose adds them to pkgs as an
  # overlay, so features and the cluster modules reach them as ordinary packages.
  packagesFor,
}:
let
  # fetchTree verifies the tree against the pin's NAR hash; a drifted tree fails here.
  tree = (builtins.fetchTree lock.pin).outPath;

  route = import ./route.nix { inherit lib; };

  # Render a `users/<name>` feature's `user = {…}` into the module system; a declared shell enables its program.
  # The uid is the lock's derived fact — a delivered file carries it before the account exists.
  userModule =
    user: decl:
    { pkgs, ... }:
    let
      name = user.name;
      cfg = decl.user or { };
      shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
    in
    {
      users.users.${name} =
        builtins.removeAttrs cfg [ "shell" ]
        // shell
        // lib.optionalAttrs (name != "root") { isNormalUser = true; }
        // lib.optionalAttrs (user ? uid && user.uid != null) { uid = user.uid; };
    }
    // lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; };

  # Symlink each placed file from the pinned tree to its dst, creating the
  # ancestor dirs owned by the file's principal.
  placeModule = files: {
    systemd.tmpfiles.rules =
      lib.unique (lib.concatMap (p: map (d: "d ${d} 0755 ${p.owner} ${p.group} -") p.dirs) files)
      ++ map (p: "L+ ${p.dst} - - - - ${tree + "/${p.src}"}") files;
  };

  # A host's machine story: one placement, so one story — the boot contract
  # and the one disk layout.
  hardwareModules = [
    ./hardware/metal/boot.nix
    (import ./hardware/metal/pool.nix { inherit impermanence; })
  ];

  mkHost =
    name: host:
    nixpkgs.lib.nixosSystem {
      modules =
        hardwareModules
        ++ [
          {
            networking.hostName = name;
            nixpkgs.hostPlatform = host.system;
            nixpkgs.overlays = [ (_: _: packagesFor host.system) ];
          }
          # The resolved cluster facts, read-only: palm derived and validated them
          # at resolve, so Nix takes them as-is (freeform) and only reads them.
          (
            { lib, ... }:
            {
              options.cluster = lib.mkOption { type = lib.types.anything; };
              config.cluster = lock;
            }
          )
          # The cluster plane, rendered onto the host: what membership *is*
          # (the member daemon) and what the cluster's facts name (log,
          # database, builder).
          # Injected, not features, because their scope is referential: a
          # service is a cluster-scoped value read by hosts that do not run it,
          # and the feature vocabulary has no term for "and every other host
          # must know".
          ./cluster/member.nix
          ./cluster/log.nix
          ./cluster/database.nix
          ./cluster/builder.nix
        ]
        ++ map (sub: route (import (tree + "/${sub}"))) host.modules
        ++ map (u: userModule u (import (tree + "/${u.module}"))) host.users
        # Per-host feature settings, fed into the schema each feature declares as
        # `options.settings.<feature>` (typed and validated there).
        ++ lib.optional (host.settings != { }) { config.settings = host.settings; }
        ++ [ (placeModule (host.files or [ ])) ];
    };
in
{
  nixosConfigurations = lib.mapAttrs mkHost lock.hosts;
}
