# The workspace's native build foundation: toolchain, crane, dev shell, the flake's checks, and
# the overlay of belmont's host packages. `config.workspace` is the interface the crates write
# into: each declares its test needs in its own nix/, and this module folds the union into the one
# nextest check and the dev shell, so the two runs carry the same binaries and environment. The
# outer function captures the flake's inputs; the inner is the flake-parts module.
{
  rust-overlay,
  crane,
  treefmt-nix,
}:
{
  lib,
  flake-parts-lib,
  inputs,
  config,
  ...
}:
let
  # rust-toolchain.toml's toolchain for `pkgs`, the one spelling rustup reads too: a bare cargo
  # outside the dev shell resolves the same rustc.
  toolchainFor =
    pkgs: (rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;

  # The host packages the crates contribute, read inside perSystem, where `config` is the system's.
  inherit (config) hostPackages;

  # The workspace built from `pkgs`: crane over the toolchain, and one argument set feeding the
  # dependency cache, the packages and the checks, so a build input reaches all three.
  workspaceFor =
    pkgs:
    let
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchainFor;
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          # filterCargoSources drops non-Rust files; the fixtures under each crate's tests/ must
          # survive it, since the tests read them, and so must the schema provision's build script
          # generates its Cloudflare client from.
          filter =
            path: type:
            (lib.hasInfix "/crates/nix/tests/" path)
            || (lib.hasInfix "/crates/build/tests/" path)
            || (lib.hasInfix "/crates/lock/tests/" path)
            || (lib.hasInfix "/crates/provision/cloudflare/" path)
            # The WIT apps' bindings read at compile time, and the apps its tests build.
            || (lib.hasInfix "/crates/apps/wit" path)
            || (lib.hasInfix "/apps/" path && !(lib.hasInfix "/apps/target" path))
            || craneLib.filterCargoSources path type;
        };
        strictDeps = true;
        # The apps' workspace has its own lock; apps' tests build it with cargo, offline.
        cargoVendorDir = craneLib.vendorMultipleCargoDeps {
          cargoLockList = [
            ./Cargo.lock
            ./apps/Cargo.lock
          ];
        };
      };
      args = commonArgs // {
        cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      };
    in
    {
      inherit pkgs craneLib args;
      # A workspace binary, named by its cargo scope; the checks own the tests.
      bin =
        pname: cargoExtraArgs:
        craneLib.buildPackage (
          args
          // {
            inherit pname cargoExtraArgs;
            doCheck = false;
          }
        );
    };
in
{
  imports = [ treefmt-nix.flakeModule ];

  options.hostPackages = lib.mkOption {
    type = lib.types.lazyAttrsOf (lib.types.functionTo lib.types.package);
    default = { };
    description = "The packages belmont adds to a host's package set, each a function of the workspace built from that package set. Each crate contributes the packages its NixOS module launches.";
  };

  options.perSystem = flake-parts-lib.mkPerSystemOption (
    { ... }:
    {
      options.workspace = lib.mkOption {
        default = { };
        description = "The workspace interface: what each crate contributes to the shared test runs.";
        type = lib.types.submodule {
          options = {
            tools = lib.mkOption {
              type = lib.types.listOf lib.types.package;
              default = [ ];
              description = "Test-time binaries, declared by the crate whose tests shell out to each; folded into the nextest check's sandbox and the dev shell both.";
            };
            env = lib.mkOption {
              type = lib.types.attrsOf lib.types.str;
              default = { };
              description = "Test-time environment, declared by the crate whose tests read each variable; folded into the nextest check and the dev shell both.";
            };
          };
        };
      };
    }
  );

  # belmont's host packages as this flake's own `packages` builds them for the package set's
  # platform, so a host's system carries the binaries a builder builds from the same pin.
  config.flake.overlays.default =
    final: _:
    lib.mapAttrs (
      name: _: inputs.self.packages.${final.stdenv.hostPlatform.system}.${name}
    ) hostPackages;

  config.perSystem =
    { config, system, ... }:
    let
      pkgs = import inputs.nixpkgs { inherit system; };
      workspace = workspaceFor pkgs;
      toolchain = toolchainFor pkgs;
    in
    {
      _module.args.pkgs = pkgs;
      # crane over the workspace's toolchain, for a crate's nix building beyond the workspace.
      _module.args.craneLib = workspace.craneLib;

      # The host packages built from the flake's own nixpkgs, and crane's dependency-only build,
      # which a fresh worktree on the same Cargo.lock substitutes.
      packages = lib.mapAttrs (_: package: package workspace) hostPackages // {
        deps = workspace.args.cargoArtifacts;
      };

      devShells.default = pkgs.mkShell (
        config.workspace.env
        // {
          packages = [
            toolchain
            pkgs.cargo-nextest
            pkgs.sccache
          ]
          ++ config.workspace.tools;
          # One warm compiler cache under every checkout; targets stay per-worktree.
          RUSTC_WRAPPER = "sccache";
        }
      );

      # `nix run .#fmt`: the whole tree, in the order the gates read it:
      # cargo's own formatter for Rust, then treefmt for everything else.
      apps.fmt = {
        type = "app";
        program = lib.getExe (
          pkgs.writeShellApplication {
            name = "fmt";
            runtimeInputs = [ toolchain ];
            text = ''
              cargo fmt --all
              ${lib.getExe config.formatter}
            '';
          }
        );
      };

      checks = {
        # The suite under nextest's `sandbox` profile, the cross-machine tests included: paired
        # iroh endpoints live on the sandbox's loopback, and the sandbox carries every
        # crate-declared binary and variable the dev shell does. The profile leaves out the tests
        # that need this machine's nix daemon, which `.config/nextest.toml` names; a bare
        # `cargo nextest run` in the dev shell runs them too.
        nextest = workspace.craneLib.cargoNextest (
          workspace.args
          // config.workspace.env
          // {
            cargoNextestExtraArgs = "--no-tests=pass --profile sandbox";
            nativeBuildInputs = config.workspace.tools;
          }
        );

        clippy = workspace.craneLib.cargoClippy (
          workspace.args
          // {
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt.enable = true;
        # The lock crate's fixture is a data repo, not belmont's source: its
        # bytes are hashed into the lock committed beside it, so a formatter
        # that rewrote them would move every hash the fixture pins. Its
        # fragments are a declaration's, and one of them is deliberately empty:
        # under features/ an empty fragment is a package and nothing else.
        # The end-to-end test's infra directory is a data repo too: an empty fragment names a
        # package.
        settings.global.excludes = [
          "crates/lock/tests/fixture/**"
          "tests/cluster/infra/features/*/default.nix"
        ];
      };
    };
}
