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
  # The builder hosts' public signing halves, in nix's trusted-public-keys
  # form. Derived like the topology and injected the same way: palm computes
  # them from the seed, a builder computes its own from its credential, and
  # both land the identical bytes — so no key is ever stored.
  trusted,
  # The plane's own binaries for a system, added to pkgs as an overlay.
  packagesFor,
  # belmont's own source, rendered into a builder host's duty environment so
  # the daemon evaluates composeLock from the revision that built it.
  belmont,
}:
let
  # fetchTree verifies each injected path against the committed hash; a
  # drifted tree fails here.
  tree = (builtins.fetchTree lock.tree).outPath;
  nixpkgs = (builtins.fetchTree (removeAttrs lock.nixpkgs [ "branch" ])).outPath;
  nixosSystem = import (nixpkgs + "/nixos/lib/eval-config.nix");
  route = import ./route.nix { inherit lib; };

  # What the pool carries, by name — the genesis agreement between the pool
  # this file builds and the daemon that converges from it. protocol/ owns
  # the copy; protocol::pool pins the daemon's constants to it.
  contract = builtins.fromJSON (builtins.readFile ../protocol/pool.json);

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
          description = "Where the cluster's services are: endpoint ids, derived at release and rendered into the closure — never learned at runtime. The one option composition writes and the daemon's module (belmont-nixos/nix) reads into the daemon's config file.";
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
                mode = lib.mkOption {
                  type = str;
                  default = "0400";
                  description = "The opened file's mode, octal — the owner's read by default. A mode granting the group a read opens the directories leading to the file to that group too, so the grant reaches it (belmont-nixos/src/bin/belmont-secrets.rs).";
                };
              };
            });
          default = [ ];
          description = "Sealed files in the closure, and where activation opens each into tmpfs (under /run/belmont-secrets) — the declarations `belmont-secrets` acts on.";
        };
      };
    };

  # Symlink each placed file to its destination, creating the ancestor dirs
  # owned by the file's principal. A plain file links into the pinned tree;
  # a secret's destination links into tmpfs, where `belmont-secrets` opens
  # the sealed bytes — consumers see one path either way.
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
            if f.secret or false then "/run/belmont-secrets" + f.dst else "${tree}/${f.src}"
          }"
        ) files;

      # What the opener acts on: the sealed bytes named by store path, so
      # they ride the closure by this declaration and not by some other
      # file's placement, and the destination the consumer's symlink points
      # at. The mode is the option's own — owner-only — since the lock
      # records placement and a secret's readership is a rule, not a knob.
      belmont.secrets = map (f: {
        source = "${tree}/${f.src}";
        target = "/run/belmont-secrets" + f.dst;
        inherit (f) owner group;
      }) secrets;
    };

  # What composes the lock's app-services: nothing. A database exists only
  # because an app asked for a projection, and apps are refused until the
  # runtime redesign (palm's manifest says so by name) — so an app-service in
  # the lock backs nothing that can exist yet. Composition names the hosts
  # that are short of the role rather than passing over the declaration in
  # silence; the hosts themselves still compose, because the plane they run
  # is whole without it.
  appServiceSeam =
    let
      declared = lib.mapAttrsToList (
        name: service: "${name} on ${lib.concatStringsSep ", " service.hosts}"
      ) (lock."app-services" or { });
    in
    lib.warnIf (declared != [ ]) (
      "belmont: the lock declares app-services (${lib.concatStringsSep "; " declared}) "
      + "and no module composes them — an app-service arrives with the runtime redesign, "
      + "which is also what would demand one"
    );

  # The plane modules a host runs: palm selects per host from the lock's
  # service tables, so the modules themselves carry no am-I-this-host
  # guards.
  serviceModules =
    name:
    let
      holds = svc: svc != null && lib.elem name svc.hosts;
      services = lock.services or { };
    in
    lib.optional (holds (services.log or null)) (import ../services/log/nix)
    ++ lib.optionals (holds (services.object or null)) [
      (import ../services/object/nix)
      { belmont.object.grace-days = services.object.grace-days; }
    ]
    ++ lib.optionals (holds (services.builder or null)) [
      (import ../services/builder/nix)
      {
        belmont.builder = {
          inherit (services.builder) jobs cores;
          repo = lock.repo;
          # Every system the lock names; the module subtracts the host's own.
          systems = lib.unique (lib.mapAttrsToList (_: host: host.system) lock.hosts);
          flake = belmont;
          # The same set this host's own closure trusts, handed to the duty
          # so every closure it builds renders it too. Whoever holds the
          # seed derives the whole set; a builder derives only its own
          # secret, so the set travels the channel the topology travels.
          inherit trusted;
        };
      }
    ];

  # A host's machine story rides its placement. The cloud story arrives
  # with the provider wave.
  hardware =
    host:
    if host.placement == "metal" then
      [
        ./hardware/metal/boot.nix
        (import ./hardware/metal/pool.nix {
          inherit impermanence contract;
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
          # The daemon: every member is one, so its module rides every host.
          (import ../belmont-nixos/nix)
          # The genesis pool — `palm build --with-closure`'s attr; a host
          # deployed over the mesh simply never has it built.
          (import ./genesis.nix {
            inherit contract;
            inherit (lock) layout;
          })
          {
            networking.hostName = name;
            nixpkgs.hostPlatform = host.system;
            nixpkgs.overlays = [ (_: _: packagesFor host.system) ];
            belmont.topology = topology;
            # A member realises what the cluster's builder signed, and
            # nothing else: `extra-` because cache.nixos.org's key is
            # nixpkgs' own default and the public cache is still where a
            # public path comes from.
            nix.settings.extra-trusted-public-keys = trusted;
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
  nixosConfigurations = appServiceSeam (lib.mapAttrs mkHost lock.hosts);
}
