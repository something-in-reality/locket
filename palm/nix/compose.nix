# The interpreter: lock (+ topology) → nixosConfigurations. palm injects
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
  # belmont's own binaries for a system, added to pkgs as an overlay.
  packagesFor,
  # belmont's own source, rendered into a builder host's environment so the
  # daemon evaluates composeLock from the revision that built it.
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
  contract = builtins.fromJSON (builtins.readFile ../../protocol/pool.json);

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

      # What `belmont-secrets` opens: the sealed bytes named by store path,
      # so they are part of the closure by this declaration and not by some other
      # file's placement, and the destination the consumer's symlink points
      # at. The lock records placement and each rule decides readership —
      # the owner reads what was sealed to its principal.
      belmont.secrets = map (f: {
        source = "${tree}/${f.src}";
        target = "/run/belmont-secrets" + f.dst;
        inherit (f) owner group;
      }) secrets;
    };

  # The belmont service modules a host runs: palm selects per host from the
  # lock's service tables, so the modules themselves carry no am-I-this-host
  # guards.
  serviceModules =
    name:
    let
      holds = svc: svc != null && lib.elem name svc.hosts;
      services = lock.services or { };
    in
    lib.optional (holds (services.log or null)) (import ../../services/log/nix)
    ++ lib.optionals (holds (services.object or null)) [
      (import ../../services/object/nix)
      { belmont.object.grace-days = services.object.grace-days; }
    ]
    ++ lib.optionals (holds (services.builder or null)) [
      (import ../../services/builder/nix)
      {
        belmont.builder = {
          inherit (services.builder) jobs cores;
          repo = lock.repo;
          # Every system the lock names; the module subtracts the host's own.
          systems = lib.unique (lib.mapAttrsToList (_: host: host.system) lock.hosts);
          flake = belmont;
          # The same set this host's own closure trusts, handed to the builder
          # so every closure it builds renders it too. Whoever holds the seed
          # derives the whole set; a builder derives only its own secret, so
          # the set travels the channel the topology travels.
          inherit trusted;
        };
      }
    ];

  # A host's machine configuration is decided by its placement, and one image format means almost
  # all of it is shared: every host mounts the same layout from the lock, and
  # the boot module is the whole of what a placement decides. The placement
  # itself arrives parsed — protocol's lock types refuse a provider palm
  # does not implement, so boot.nix dispatches on structure.
  hardware = host: [
    (import ../../belmont-nixos/nix/boot.nix { inherit (host) placement; })
    (import ../../belmont-nixos/nix/pool.nix {
      inherit impermanence contract;
      inherit (lock) layout;
    })
  ];

  mkHost =
    name: host:
    nixosSystem {
      system = null;
      modules =
        hardware host
        ++ [
          # The host options (belmont.persist/topology/secrets), defined
          # beside the daemon that consumes them.
          (import ../../belmont-nixos/nix/options.nix)
          # The daemon: every host runs one, so its module is placed on them all.
          (import ../../belmont-nixos/nix)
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
            # A host realises what the cluster's builder signed, and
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
  nixosConfigurations = lib.mapAttrs mkHost lock.hosts;
}
