# One evaluation of composeLock over the committed fixture, projected to
# the data palm/tests/compose.rs asserts. Evaluation only: forcing each
# host's drvPaths instantiates and never builds. The injection is `palm
# build`'s own — the committed lock carries hashes alone, the caller
# re-materialises the roots, and fetchTree verifies path against hash; the
# nixpkgs node is overridden the same way, so evaluation never reaches the
# network. BLESS=1 through palm/tests/resolve.rs re-authors an edited
# fixture.
{
  # The workspace root: compose.nix and the crate modules it imports are
  # read from this tree, so the tests evaluate the working tree's compose.
  workspace,
  # The flake's own nixpkgs, standing in for the lock's pin.
  nixpkgs,
  nixpkgsNarHash,
  impermanence,
}:
let
  lib = import (nixpkgs + "/lib");
  fixture = workspace + "/palm/tests/fixtures/compose";
  lock = builtins.fromJSON (builtins.readFile (fixture + "/clusters/fixture/cluster.lock"));
  roots = builtins.path {
    name = "source";
    path = fixture;
    filter = path: _: baseNameOf path != "clusters";
  };
  pinned = lock // {
    tree = lock.tree // {
      path = "${roots}";
    };
    nixpkgs = {
      type = "path";
      path = nixpkgs;
      narHash = nixpkgsNarHash;
    };
  };

  # Fixture endpoint ids: shaped like the real thing, derived from nothing —
  # the option is typed, the daemon is not here to dial.
  topology = {
    log = [ "1507cbdb419dedfe77a65f34cdf80c6f9a2e324a6751aec8f538a5b6e9b8e849" ];
    object = [ "9630db08090ddada401d782ccb4c6d219f4dd97d57c79a5a4b2d24658efe6ac5" ];
  };
  # A builder's public signing half in trusted-public-keys form, shaped as
  # `builder::sign::public_key` renders it. A constant, like the endpoint
  # ids: what the compose tests prove is pass-through. That the value palm
  # derives from the seed is the one a builder derives from its credential
  # is proved by palm/src/seed.rs's `the_trusted_key_is_the_builders_own`.
  trusted = [
    "belmont-fixture-metal:ljDbCAkN2tpAHXgsy0xtIZ9N2X1Xx5paSy0kZY7+asU="
  ];

  # Evaluation-only stand-ins for belmont's own binaries: the real packages
  # build in their own checks, and a unit's text needs only an outPath.
  packagesFor =
    system:
    let
      stub =
        name:
        builtins.derivation {
          inherit name system;
          builder = "/bin/false";
        };
    in
    {
      iggy-server = stub "iggy-server";
      belmont-nixos = stub "belmont-nixos";
      belmont-log-credential = stub "belmont-log-credential";
    };

  compose =
    { lock, topology }:
    (import (workspace + "/palm/nix/compose.nix") {
      inherit
        lib
        lock
        topology
        trusted
        packagesFor
        ;
      impermanence = {
        nixosModules.impermanence = import (impermanence + "/nixos.nix");
      };
      belmont = toString workspace;
    }).nixosConfigurations;

  composed = compose {
    lock = pinned;
    inherit topology;
  };

  # The three attrs palm builds: the toplevel a deploy names, and the uki
  # and pool `palm build` assembles a disk from.
  build = host: {
    toplevel = host.config.system.build.toplevel.drvPath;
    uki = host.config.system.build.uki.drvPath;
    pool = host.config.system.build.pool.drvPath;
  };

  # One host, rendered: what compose.rs asserts, host by host.
  rendered =
    host:
    let
      c = host.config;
      daemon = c.systemd.services."belmont-nixos";
      secrets_unit = c.systemd.services."belmont-secrets";
      sources = c.boot.initrd.systemd.services."belmont-persist-sources";
      persist = kind: lib.filter (p: p.${kind} != null) c.belmont.persist;
    in
    {
      system = c.nixpkgs.hostPlatform.system;
      drv = build host;
      units = lib.attrNames c.systemd.services;
      daemon = {
        load_credential = daemon.serviceConfig.LoadCredentialEncrypted;
        environment = lib.attrNames daemon.environment;
      };
      secrets_unit = {
        type = secrets_unit.serviceConfig.Type;
        load_credential = secrets_unit.serviceConfig.LoadCredentialEncrypted;
        inherit (secrets_unit) before;
        required_by = secrets_unit.requiredBy;
      };
      topology_log = c.belmont.topology.log;
      trusted_keys = c.nix.settings.extra-trusted-public-keys;
      udp_ports = c.networking.firewall.allowedUDPPorts;
      substituters = c.nix.settings.extra-substituters;
      secret_root_rules = lib.filter (lib.hasPrefix "d /run/belmont-secrets") c.systemd.tmpfiles.rules;
      secret_targets = map (s: s.target) c.belmont.secrets;
      persist_directories = map (p: p.directory) (persist "directory");
      persist_files = map (p: p.file) (persist "file");
      boot = {
        systemd_boot = c.boot.loader.systemd-boot.enable;
        initrd_systemd = c.boot.initrd.systemd.enable;
        esp_device = c.fileSystems."/boot".device;
        nix_options = c.fileSystems."/nix".options;
        kernel_params = c.boot.kernelParams;
        uki_cmdline = c.boot.uki.settings.UKI.Cmdline;
        initrd_modules = c.boot.initrd.availableKernelModules;
      };
      persist_sources = {
        inherit (sources) enable before;
        required_by = sources.requiredBy;
      };
    };

  metal = composed.metal.config;
in
builtins.addErrorContext
  (
    "the lock palm writes is not a lock compose can read — "
    + "palm/tests/fixtures/compose/clusters/fixture/cluster.lock is the lock "
    + "palm/tests/resolve.rs asserts resolve authors, and composeLock must interpret it; "
    + "a break here is discovered after `palm apply` has made a rev truth"
  )
  {
    inherit topology trusted;
    hosts = lib.mapAttrs (_: rendered) composed;

    # The log host's render: the broker bound where its client dials it,
    # and the root credential rendered by a unit that asks for the boot
    # credential by the document's name.
    log = {
      tcp_address = metal.systemd.services."belmont-log".environment.IGGY_TCP_ADDRESS;
      environment_file = metal.systemd.services."belmont-log".serviceConfig.EnvironmentFile;
      after = metal.systemd.services."belmont-log".after;
      credential_load =
        metal.systemd.services."belmont-log-credential".serviceConfig.LoadCredentialEncrypted;
    };

    # The object host's render: the lock's retention window, arrived.
    object = {
      grace_days = composed.worker.config.belmont.object.grace-days;
    };

    # The builder host's render: the derived emulation set, the lock's
    # knobs, and the build task's environment.
    builder = {
      emulated_systems = metal.boot.binfmt.emulatedSystems;
      max_jobs = metal.nix.settings.max-jobs;
      cores = metal.nix.settings.cores;
      repo = metal.belmont.builder.repo;
      trusted = metal.belmont.builder.trusted;
    };

    # The same lock with an image recorded on the cloud host — composed
    # again, so Rust can hold the derivations identical: the image is
    # palm's alone and nix never reads it.
    tenant_with_image =
      build
        (compose {
          lock = pinned // {
            hosts = pinned.hosts // {
              tenant = pinned.hosts.tenant // {
                image = {
                  name = "belmont-fixture-tenant-0123456789abcdef";
                  size-gb = 3;
                };
              };
            };
          };
          inherit topology;
        }).tenant;

    # A cluster naming a different log host — composed again, so Rust can
    # hold the toplevels apart: relocating the role reaches every host as
    # an ordinary deploy.
    relocated =
      let
        moved = compose {
          lock = pinned;
          topology = topology // {
            log = [ "9630db08090ddada401d782ccb4c6d219f4dd97d57c79a5a4b2d24658efe6ac5" ];
          };
        };
      in
      {
        metal_toplevel = moved.metal.config.system.build.toplevel.drvPath;
        worker_toplevel = moved.worker.config.system.build.toplevel.drvPath;
      };
  }
