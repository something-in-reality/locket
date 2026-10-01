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
  # dependency cache, the packages and the checks, so adding a build input never desyncs them.
  workspaceFor =
    pkgs:
    let
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchainFor;
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          # filterCargoSources drops non-Rust files; the sets the build reads must survive it:
          # the `.proto` schemas protocol's build script compiles, the fixtures under each crate's
          # tests/, and protocol/machine.json, which a pinning test holds its type to.
          filter =
            path: type:
            (lib.hasSuffix ".proto" path)
            || (lib.hasInfix "/crates/nix/tests/" path)
            || (lib.hasInfix "/crates/build/tests/" path)
            || (lib.hasInfix "/crates/lock/tests/" path)
            || (lib.hasSuffix "/crates/protocol/machine.json" path)
            || craneLib.filterCargoSources path type;
        };
        strictDeps = true;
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

  # belmont's host packages built from the package set this overlay extends: a host's system
  # carries them from its own nixpkgs pin.
  config.flake.overlays.default =
    final: _: lib.mapAttrs (_: package: package (workspaceFor final)) hostPackages;

  config.perSystem =
    { config, system, ... }:
    let
      pkgs = import inputs.nixpkgs { inherit system; };
      workspace = workspaceFor pkgs;
      toolchain = toolchainFor pkgs;
    in
    {
      _module.args.pkgs = pkgs;

      # The host packages built from the flake's own nixpkgs, and crane's dependency-only build:
      # the store path a fresh worktree on the same Cargo.lock substitutes instead of recompiling
      # every dependency.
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
        # The whole suite, the cross-machine tests included: a scratch broker
        # and paired iroh endpoints live on the sandbox's loopback. Nothing is
        # `#[ignore]`d, and the sandbox carries every crate-declared binary
        # and variable the dev shell does, so this check and a bare
        # `cargo nextest run` in the dev shell are the same run.
        nextest = workspace.craneLib.cargoNextest (
          workspace.args
          // config.workspace.env
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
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
        settings.global.excludes = [ "crates/lock/tests/fixture/**" ];
      };
    };
}
