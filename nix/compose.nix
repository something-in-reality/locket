# The one interpreter: clusters/<c>/lock → nixosConfigurations.
#
# palm applies this (through `lib.composeLock`) to a lock it has just written
# and a feature tree it has re-materialised: the lock carries the facts and a
# `pin` (the tree's content hash), and palm injects the tree's store path into
# that pin. This file reads the facts and imports the real config `.nix` from
# the pinned tree, which `fetchTree` checks against the pin. A host's machine
# story is its platform module — palm's disk rule and boot contract on metal,
# the provider's image contract in the cloud — named by the lock.
{
  lib,
  nixpkgs,
  lock,
  # Builds palm's own native packages ({ irohd, iroh-relay }) for a system;
  # compose adds them to pkgs as an overlay, so features reach them as ordinary
  # packages (pkgs.irohd, pkgs.iroh-relay).
  packagesFor,
}:
let
  # The feature tree: palm injects its store path into the pin, and fetchTree
  # checks that path against the pin's NAR hash before returning the realized
  # store path — a tree that drifted from the lock fails here. compose imports
  # the real `.nix` from the result.
  tree = (builtins.fetchTree lock.pin).outPath;

  # Route an imported module's class fragments into the module system —
  # `system.` (every OS), `nixos.` (Linux); a fragment may itself be a module
  # function. Unclassed keys are a feature-authoring error, caught here.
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

  # Render a `users/<name>` feature's `user = {…}` declaration into the module
  # system; declaring a shell enables its program.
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

  # The platform module a lock entry names: palm decided at resolve, compose
  # only maps the name. An unknown platform fails the attr lookup loudly.
  platforms = {
    metal = ./metal.nix;
    digitalocean = "${nixpkgs}/nixos/modules/virtualisation/digital-ocean-config.nix";
  };

  mkHost =
    name: host:
    nixpkgs.lib.nixosSystem {
      modules = [
        platforms.${host.platform}
        {
          networking.hostName = name;
          nixpkgs.hostPlatform = host.system;
          # palm's native binaries join pkgs for this host's arch, so features
          # reach them as ordinary packages (pkgs.irohd, pkgs.iroh-relay).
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
