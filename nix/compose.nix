# The one interpreter: clusters/<c>/lock → nixosConfigurations.
#
# palm enumerates every config module and home file into the lock; this file
# interprets that enumeration: import each Nix value, route its classes, and
# hand the fragments to the module system. A host's hardware is its own
# hosts/<h>/hardware.nix, imported directly — palm models none of it.
{
  lib,
  nixpkgs,
  disko,
  root,
  # system → palm's own native packages for it ({ palmd, iroh-relay }); the
  # runtime feature places them on every buildable host.
  palmFor,
}:
let
  # Modules and users are inlined as text in the lock — these interpreters read
  # the lock, never the repo. Files still resolve their content from `root`
  # (next slice inlines them too).
  moduleOf = import ./modules.nix { inherit lib; };
  userModule = import ./users.nix { inherit lib; };
  inherit (import ./files.nix { inherit lib root; }) placeModule;

  clustersDir = root + "/clusters";
  clusterNames =
    if builtins.pathExists clustersDir then
      builtins.attrNames (
        lib.filterAttrs (
          n: t: t == "directory" && builtins.pathExists (clustersDir + "/${n}/lock")
        ) (builtins.readDir clustersDir)
      )
    else
      [ ];

  readLock = name: builtins.fromJSON (builtins.readFile (clustersDir + "/${name}/lock"));

  # compose builds one cluster's hosts; the flat nixosConfigurations namespace
  # holds a single cluster, so a second is named at resolve time, not here.
  lock =
    if clusterNames == [ ] then
      null
    else if lib.length clusterNames == 1 then
      readLock (builtins.head clusterNames)
    else
      throw "clusters/ holds ${toString (lib.length clusterNames)} clusters — compose builds one";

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
        # The host's own hardware; palm models none of it.
        (root + "/hosts/${name}/hardware.nix")
        {
          networking.hostName = name;
          nixpkgs.hostPlatform = h.system;
          # system != null ⟺ the report exists (its only source)
          hardware.facter.reportPath = root + "/hosts/${name}/facter.json";
        }
        # The host's packages, installed by name (every bare feature marker).
        ({ pkgs, ... }: { environment.systemPackages = map (pkg: pkgs.${pkg}) h.packages; })
      ]
      ++ map moduleOf h.modules
      ++ map userModule h.users
      ++ lib.optional ((h.files or [ ]) != [ ]) (placeModule h.files);
    };
in
{
  nixosConfigurations = if lock == null then { } else lib.mapAttrs mkHost buildable;
}
