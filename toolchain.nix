# The workspace's native build foundation: toolchain, crane, dev shell, and
# the flake's checks. `config.workspace` is the interface the crates write
# into: each declares its packages and test needs in its own nix/, and this module
# folds the union into the one nextest check and the dev shell, so the two
# runs carry the same binaries and environment and cannot desync. The outer
# function captures the flake's inputs; the inner is the flake-parts module.
{
  rust-overlay,
  crane,
  treefmt-nix,
}:
{
  lib,
  flake-parts-lib,
  inputs,
  ...
}:
{
  imports = [ treefmt-nix.flakeModule ];

  options.perSystem = flake-parts-lib.mkPerSystemOption (
    { ... }:
    {
      options.workspace = lib.mkOption {
        default = { };
        description = "The workspace interface: the crane internals crates build through, and what each crate contributes to the shared test runs and to a host's package set.";
        type = lib.types.submodule {
          options = {
            craneLib = lib.mkOption {
              type = lib.types.raw;
              internal = true;
            };
            args = lib.mkOption {
              type = lib.types.raw;
              internal = true;
            };
            bin = lib.mkOption {
              type = lib.types.raw;
              internal = true;
              description = "One workspace binary, named by its cargo scope: pname: cargoExtraArgs: package. The checks own the tests.";
            };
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
            hostPackages = lib.mkOption {
              type = lib.types.attrsOf lib.types.package;
              default = { };
              description = "The binaries composed into every host's pkgs: each crate contributes the packages its NixOS module launches.";
            };
          };
        };
      };
    }
  );

  config.perSystem =
    { config, system, ... }:
    let
      pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };

      # The toolchain is rust-toolchain.toml's, the one spelling rustup reads
      # too: a bare cargo outside this shell resolves the same rustc.
      toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

      # One arg set feeds the dep cache, the packages, and the checks, so
      # adding a build input can never desync them.
      commonArgs = {
        src = lib.cleanSourceWith {
          src = craneLib.path inputs.self.outPath;
          # filterCargoSources drops non-Rust files; the sets the build reads
          # must survive it: the `.proto` schemas protocol's build script
          # compiles, crates/nix/tests' narinfo and path-info documents its
          # format tests hold byte for byte, build/tests' credential fixtures
          # its assembly tests hold byte for byte, lock/tests' data repo and
          # the documents it holds authoring to, protocol/{pool,machine,
          # layout}.json (the documents nix reads and a pinning test holds each
          # declaring type to), and every crate's nix/, which build embeds in
          # its binary.
          filter =
            path: type:
            (lib.hasSuffix ".proto" path)
            || (lib.hasInfix "/crates/nix/tests/" path)
            || (lib.hasInfix "/crates/build/tests/" path)
            || (lib.hasInfix "/crates/lock/tests/" path)
            || (lib.hasSuffix "/crates/protocol/pool.json" path)
            || (lib.hasSuffix "/crates/protocol/machine.json" path)
            || (lib.hasSuffix "/crates/protocol/layout.json" path)
            || (lib.hasInfix "/nix/" path && lib.hasSuffix ".nix" path)
            || craneLib.filterCargoSources path type;
        };
        strictDeps = true;
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      args = commonArgs // {
        inherit cargoArtifacts;
      };
    in
    {
      _module.args.pkgs = pkgs;

      workspace = {
        inherit craneLib args;
        # A workspace binary, named by its cargo scope; the checks own the
        # tests.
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

      # crane's dependency-only build: the store path a fresh worktree on the same
      # Cargo.lock substitutes instead of recompiling every dependency.
      packages.deps = cargoArtifacts;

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
        nextest = craneLib.cargoNextest (
          args
          // config.workspace.env
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
            nativeBuildInputs = config.workspace.tools;
            # The compose tests instantiate through a nested nix; the
            # sandbox has no daemon, so they evaluate against a scratch
            # store of their own.
            BELMONT_EVAL_STORE = "1";
          }
        );

        clippy = craneLib.cargoClippy (
          args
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
