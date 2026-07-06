# The one interpreter: lock → nixosConfigurations. palm injects the feature
# tree's store path into the pin; fetchTree verifies it. A host's machine
# story is its platform module, named by the lock.
{
  lib,
  nixpkgs,
  disko,
  impermanence,
  lock,
  # Builds palm's own native packages ({ irohd, iroh-relay }) for a system;
  # compose adds them to pkgs as an overlay, so features reach them as ordinary
  # packages (pkgs.irohd, pkgs.iroh-relay).
  packagesFor,
}:
let
  # fetchTree verifies the tree against the pin's NAR hash; a drifted tree fails here.
  tree = (builtins.fetchTree lock.pin).outPath;

  # Route class fragments: system. (every OS), nixos. (Linux). Unclassed keys fail loudly.
  route =
    raw:
    { pkgs, ... }@args:
    let
      v = if lib.isFunction raw then raw args else raw;
      apply = frag: if lib.isFunction frag then frag args else frag;
      unclassed = lib.filter (
        k:
        !(lib.elem k [
          "system"
          "nixos"
        ])
      ) (lib.attrNames v);
    in
    if unclassed != [ ] then
      throw "a module has unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
    else
      lib.recursiveUpdate (apply (v.system or { })) (apply (v.nixos or { }));

  # Render a `users/<name>` feature's `user = {…}` into the module system; a declared shell enables its program.
  userModule =
    name: decl:
    { pkgs, ... }:
    let
      cfg = decl.user or { };
      shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
    in
    {
      users.users.${name} =
        builtins.removeAttrs cfg [ "shell" ]
        // shell
        // lib.optionalAttrs (name != "root") { isNormalUser = true; };
    }
    // lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; };

  # Symlink each placed file from the pinned tree to its dst, creating the
  # ancestor dirs owned by the file's principal.
  placeModule = files: {
    systemd.tmpfiles.rules =
      lib.unique (lib.concatMap (p: map (d: "d ${d} 0755 ${p.owner} ${p.group} -") p.dirs) files)
      ++ map (p: "L+ ${p.dst} - - - - ${tree + "/${p.src}"}") files;
  };

  # A host's machine story: its platform, and on metal its disk layout.
  # Unknown values fail the attr lookup loudly.
  platformModules =
    host:
    {
      metal =
        {
          pool = [
            ./hardware/boot.nix
            (import ./hardware/pool.nix { inherit disko impermanence; })
          ];
          flat = [
            ./hardware/boot.nix
            ./hardware/flat.nix
          ];
        }
        .${host.layout};
      digitalocean = [ "${nixpkgs}/nixos/modules/virtualisation/digital-ocean-config.nix" ];
    }
    .${host.platform};

  mkHost =
    name: host:
    nixpkgs.lib.nixosSystem {
      modules =
        platformModules host
        ++ [
          {
            networking.hostName = name;
            nixpkgs.hostPlatform = host.system;
            # palm's binaries join pkgs so features reach them as pkgs.irohd, pkgs.iroh-relay.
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
          # (the daemons) and what the cluster's facts name (log, palm).
          # Injected, not features — membership is not optional, so it is
          # not declarable.
          ./cluster/irohd.nix
          ./cluster/palmd.nix
          ./cluster/log.nix
          ./cluster/palm.nix
        ]
        ++ map (sub: route (import (tree + "/${sub}"))) host.modules
        ++ map (u: userModule u.name (import (tree + "/${u.module}"))) host.users
        # Per-host feature settings, fed into the schema each feature declares as
        # `options.settings.<feature>` (typed and validated there).
        ++ lib.optional (host.settings != { }) { config.settings = host.settings; }
        ++ lib.optional ((host.files or [ ]) != [ ]) (placeModule host.files);
    };
in
{
  nixosConfigurations = lib.mapAttrs mkHost lock.hosts;
}
