# The one interpreter: clusters/<c>/lock → nixosConfigurations.
#
# palm hands Nix two content-addressed things: the lock (the `data` input) and,
# inside it, a `pin` to the feature tree. This file reads facts from the lock
# and imports the real config `.nix` from the pinned tree — it no longer
# interprets inlined text. A host's hardware is its own hosts/<h>/hardware.nix,
# imported from the same pin.
{
  lib,
  nixpkgs,
  disko,
  lock,
  # system → palm's own native packages for it ({ irohd, iroh-relay }); the
  # runtime feature places them on every buildable host.
  palmFor,
}:
let
  # The feature tree, located and integrity-checked by its pin (a flake.lock
  # `path` node): fetchTree verifies the NAR hash and returns the realized
  # store path. compose imports the real `.nix` from it.
  tree = (builtins.fetchTree lock.pin).outPath;

  # modules.nix/users.nix are thin class-routers over already-imported real
  # modules — system. (every OS) and nixos. (Linux). No text is interpreted.
  route = import ./modules.nix { inherit lib; };
  userModule = import ./users.nix { inherit lib; };
  inherit (import ./files.nix { inherit lib tree; }) placeModule;

  # Hosts with a hardware report are buildable; the rest are declared only.
  buildable = lib.filterAttrs (_: h: h.system != null) lock.hosts;

  mkHost =
    name: h:
    nixpkgs.lib.nixosSystem {
      specialArgs = {
        lock012 = lock;
        hostName012 = name;
        settings012 = h.settings;
        palm012 = palmFor h.system;
      };
      modules = [
        disko.nixosModules.disko
        # The host's own hardware, from the pinned tree; palm models none of it.
        (tree + "/hosts/${name}/hardware.nix")
        {
          networking.hostName = name;
          nixpkgs.hostPlatform = h.system;
          # system != null ⟺ the report exists (its only source)
          hardware.facter.reportPath = tree + "/hosts/${name}/facter.json";
        }
        # The host's packages, installed by name (every bare feature marker).
        ({ pkgs, ... }: { environment.systemPackages = map (pkg: pkgs.${pkg}) h.packages; })
      ]
      ++ map (sub: route (import (tree + "/${sub}"))) h.modules
      ++ map (u: userModule u.name (import (tree + "/${u.module}"))) h.users
      ++ lib.optional ((h.files or [ ]) != [ ]) (placeModule h.files);
    };
in
{
  nixosConfigurations = lib.mapAttrs mkHost buildable;
}
