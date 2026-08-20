# The builder host: nix tuned to the lock's declared knobs, binfmt for
# every system the lock names except this host's own, and the unpinned belmont
# source the daemon evaluates from, carried in the unit's environment here.
# Placement is the composer's (build/nix/compose.nix): the module is
# selected exactly for hosts in the lock's builder service, so it carries
# no am-I-this-host guard, and every option is required — the lock always
# carries a value, so a default would only launder a missing render.
{
  lib,
  pkgs,
  config,
  ...
}:
{
  options.belmont.builder = {
    jobs = lib.mkOption {
      type = lib.types.ints.unsigned;
      example = 2;
      description = "Concurrent derivations (nix.settings.max-jobs) — from the lock, also passed to each build as --max-jobs.";
    };
    cores = lib.mkOption {
      type = lib.types.ints.unsigned;
      example = 4;
      description = "Cores per derivation (nix.settings.cores); 0 gives each job the machine.";
    };
    repo = lib.mkOption {
      type = lib.types.str;
      example = "https://github.com/012-dev/infra.git";
      description = "The data repo's declared git url — where the builder fetches the revisions it publishes as Head.";
    };
    systems = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      example = [
        "aarch64-linux"
        "x86_64-linux"
      ];
      description = "Every system the lock's hosts build for; the host emulates all but its own.";
    };
    flake = lib.mkOption {
      type = lib.types.str;
      description = "The belmont source the builder evaluates a composition from, carrying no revision — each build pins it to the revision that build's own lock declares.";
    };
  };

  config =
    let
      cfg = config.belmont.builder;
    in
    {
      nix.settings = {
        max-jobs = cfg.jobs;
        cores = cfg.cores;
        # The builder's every nix invocation — flake prefetch, build --expr —
        # is flakes-shaped; the builder host grants that itself
        # rather than leaning on a settings selection. The fetch of a private
        # data repo uses nix's own `access-tokens`, which the cluster
        # declares as a sealed file activation lands and nix.conf includes; a
        # public repo declares none and the fetch is anonymous.
        experimental-features = [
          "nix-command"
          "flakes"
        ];
      };
      # Emulation is first class: an emulated build is the same derivation
      # as a native one, so any builder serves any system — a preference,
      # never a constraint. The binfmt module renders these into
      # nix.settings.extra-platforms and the sandbox paths itself.
      boot.binfmt.emulatedSystems = lib.filter (s: s != pkgs.stdenv.hostPlatform.system) cfg.systems;
      systemd.services.belmont-nixos.environment.BELMONT_FLAKE = cfg.flake;
    };
}
