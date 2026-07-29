# The one interpreter: lock (+ topology) → nixosConfigurations. palm injects
# store paths into the lock's two pins and fetchTree verifies them; the
# cluster's hosts evaluate under the lock's own nixpkgs, so palm's modules
# stay on option surface that is stable across releases.
{
  # belmont's lib, for the plumbing here — each host's evaluation carries the
  # lock-pinned nixpkgs' own lib.
  lib,
  impermanence,
  lock,
  # Where the services are: endpoint ids `release` derives from the seed and
  # publishes in Build. An explicit argument beside the lock — the lock
  # never carries an endpoint — and null only where nothing will dial
  # (evaluation gates).
  topology,
  # The plane's own binaries for a system, added to pkgs as an overlay.
  packagesFor,
}:
let
  # fetchTree verifies each injected path against the committed hash; a
  # drifted tree fails here.
  tree = (builtins.fetchTree lock.tree).outPath;
  nixpkgs = (builtins.fetchTree (removeAttrs lock.nixpkgs [ "branch" ])).outPath;
  nixosSystem = import (nixpkgs + "/nixos/lib/eval-config.nix");
  route = import ./route.nix { inherit lib; };

  # The typed surface plane modules write into and palm's machinery reads.
  optionsModule =
    { lib, ... }:
    {
      options.belmont = {
        persist = lib.mkOption {
          type =
            with lib.types;
            listOf (
              coercedTo str (d: { directory = d; }) (submodule {
                options = {
                  directory = lib.mkOption { type = str; };
                  user = lib.mkOption {
                    type = str;
                    default = "root";
                  };
                  group = lib.mkOption {
                    type = str;
                    default = "root";
                  };
                  mode = lib.mkOption {
                    type = str;
                    default = "0755";
                  };
                };
              })
            );
          default = [ ];
          description = "What survives a reboot — declared by the module that owns each path, merged by composition, consumed by the pool.";
        };
        topology = lib.mkOption {
          type =
            with lib.types;
            nullOr (submodule {
              options = {
                log = lib.mkOption { type = listOf str; };
                object = lib.mkOption {
                  type = listOf str;
                  default = [ ];
                };
              };
            });
          default = null;
          description = "Where the cluster's services are: endpoint ids, derived at release and rendered into the closure — never learned at runtime.";
        };
        secrets = lib.mkOption {
          type =
            with lib.types;
            listOf (submodule {
              options = {
                source = lib.mkOption { type = path; };
                target = lib.mkOption { type = str; };
                owner = lib.mkOption { type = str; };
                group = lib.mkOption { type = str; };
              };
            });
          default = [ ];
          description = "Sealed files in the closure, and where activation opens each into tmpfs (under /run/012-secrets).";
        };
      };
    };

  # Symlink each placed file to its destination, creating the ancestor dirs
  # owned by the file's principal. A plain file links into the pinned tree;
  # a secret's destination links into tmpfs, where activation opens the
  # sealed bytes — consumers see one path either way.
  placeModule =
    files:
    let
      secrets = lib.filter (f: f.secret or false) files;
    in
    { lib, ... }:
    {
      systemd.tmpfiles.rules =
        lib.unique (lib.concatMap (f: map (d: "d ${d} 0755 ${f.owner} ${f.group} -") (f.dirs or [ ])) files)
        ++ map (
          f:
          "L+ ${f.dst} - - - - ${
            if f.secret or false then "/run/012-secrets" + f.dst else "${tree}/${f.src}"
          }"
        ) files;

      belmont.secrets = map (f: {
        source = "${tree}/${f.src}";
        target = "/run/012-secrets" + f.dst;
        inherit (f) owner group;
      }) secrets;

      # The opener: derive the host's age identity from its credential and
      # open each sealed source to its tmpfs target. That derivation is the
      # daemon's (belmont-nixos) — until it lands, the unit fails by naming
      # it rather than leaving dangling links unexplained.
      systemd.services."012-secrets" = lib.mkIf (secrets != [ ]) {
        description = "012 secrets: open sealed files into tmpfs";
        wantedBy = [ "multi-user.target" ];
        serviceConfig.Type = "oneshot";
        script = ''
          echo "012-secrets: the opener arrives with the belmont-nixos daemon;" >&2
          echo "sealed files are in the closure, unopened — their symlinks dangle." >&2
          exit 1
        '';
      };
    };

  # The plane modules a host runs: palm selects per host from the lock's
  # service tables, so the modules themselves carry no am-I-this-host
  # guards. object and builder arrive with their crates (the parallel
  # wave), and database with the app-services pass — until each module
  # lands, its hosts compose without the role; that absence is the named
  # seam.
  serviceModules =
    name:
    let
      holds = svc: svc != null && lib.elem name svc.hosts;
      services = lock.services or { };
    in
    lib.optional (holds (services.log or null)) (import ../services/log/nix);

  # A host's machine story rides its placement. The cloud story arrives
  # with the provider wave.
  hardware =
    host:
    if host.placement == "metal" then
      [
        ./hardware/metal/boot.nix
        (import ./hardware/metal/pool.nix {
          inherit impermanence;
          inherit (lock) layout;
        })
      ]
    else
      throw "cloud hardware: the `${host.placement.cloud}` machine story arrives with the provider wave";

  mkHost =
    name: host:
    nixosSystem {
      system = null;
      modules =
        hardware host
        ++ [
          optionsModule
          {
            networking.hostName = name;
            nixpkgs.hostPlatform = host.system;
            nixpkgs.overlays = [ (_: _: packagesFor host.system) ];
            belmont.topology = topology;
          }
          (placeModule (host.files or [ ]))
        ]
        ++ serviceModules name
        ++ lib.concatMap (
          f:
          route.select {
            inherit tree;
            root = "features";
            name = f;
            convention = true;
          }
        ) host.features
        ++ lib.concatMap (
          s:
          route.select {
            inherit tree;
            root = "settings";
            name = s;
          }
        ) host.settings
        ++ lib.concatMap (
          u:
          route.select {
            inherit tree;
            root = "users";
            name = u;
          }
        ) host.users;
    };
in
{
  nixosConfigurations = lib.mapAttrs mkHost lock.hosts;
}
