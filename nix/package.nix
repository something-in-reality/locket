# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names, with one
# dependency-only build per target:
#
# - `components`: every crate under components/ built for wasm32-wasip3 in release, as
#   `<name>/<name>.wasm` beside `<name>/world.wit`.
# - `locket`: the `locket` command, which reads that directory from `LOCKET_COMPONENTS`, named
#   at build time.
# - `kernel`: the same binary with an empty `LOCKET_COMPONENTS`, which a host runs, so a host's
#   closure holds no component.
# - `launcher`, on a Mac: the program launchd runs as the daemon `locket`.
#
# `workspace`, a module argument of each system, holds what checks.nix and dev.nix build with.
{ inputs, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

      version = (lib.importTOML ../Cargo.toml).workspace.package.version;

      # The workspace's Cargo sources, its WIT, nextest's configuration, and the compiler messages
      # its compile-fail tests expect; less the proofs and the launcher, which are not members.
      src = lib.fileset.toSource {
        root = ../.;
        fileset =
          lib.fileset.difference
            (lib.fileset.unions [
              (craneLib.fileset.commonCargoSources ../.)
              (lib.fileset.fileFilter (file: file.hasExt "wit" || file.hasExt "stderr") ../.)
              ../.config
            ])
            (
              lib.fileset.unions [
                (lib.fileset.maybeMissing ../proofs)
                ../bin/launcher
              ]
            );
      };

      # ring's C compiled for wasm32-wasip3 by the unwrapped clang of rustc's LLVM, whose objects
      # link with WASI 0.3's cooperative threading, and archived by its llvm-ar; and 128-bit SIMD,
      # which wasmtime compiles to the host's vector instructions.
      wasmEnv =
        let
          llvm = pkgs.llvmPackages_23;
        in
        {
          CC_wasm32_wasip3 = "${llvm.clang-unwrapped}/bin/clang";
          AR_wasm32_wasip3 = "${llvm.llvm}/bin/llvm-ar";
          CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = "-C target-feature=+simd128";
        };

      # Each component's name, its directory's and its package's.
      names = lib.attrNames (
        lib.filterAttrs (_: type: type == "directory") (builtins.readDir ../components)
      );

      # The components' release build: each package version-qualified, as `log` alone is also a
      # crate of the registry.
      wasm = {
        inherit src version;
        pname = "locket-components";
        strictDeps = true;
        env = wasmEnv;
        buildPhaseCargoCommand = "cargoWithProfile build --locked --target wasm32-wasip3 ${
          lib.concatMapStringsSep " " (name: "-p ${name}@${version}") names
        }";
        doCheck = false;
      };

      components = craneLib.mkCargoDerivation (
        wasm
        // {
          cargoArtifacts = craneLib.buildDepsOnly wasm;
          doInstallCargoArtifacts = false;
          installPhaseCommand = lib.concatMapStrings (name: ''
            install -D -m 0444 target/wasm32-wasip3/release/${lib.replaceStrings [ "-" ] [ "_" ] name}.wasm \
              $out/${name}/${name}.wasm
            install -m 0444 components/${name}/world.wit $out/${name}/world.wit
          '') names;
        }
      );

      native = {
        inherit src version;
        pname = "locket";
        strictDeps = true;
      };

      # The native dependencies as the binary's release build, clippy and the tests compile them.
      nativeDeps = craneLib.buildDepsOnly (
        native
        // {
          buildPhaseCargoCommand = ''
            cargo build --locked --release -p locket-cli
            cargo check --locked --workspace --all-targets
            cargo test --locked --workspace --no-run
          '';
          doCheck = false;
        }
      );

      # The `locket` binary, reading its components from the directory `components`.
      binary =
        pname: components:
        craneLib.buildPackage (
          native
          // {
            inherit pname;
            cargoArtifacts = nativeDeps;
            cargoExtraArgs = "--locked -p locket-cli";
            env = {
              LOCKET_VERSION = version;
              LOCKET_COMPONENTS = "${components}";
            };
            doCheck = false;
            meta = {
              mainProgram = "locket";
              description = "Run your machines and accounts";
              homepage = "https://github.com/something-in-reality/locket";
              license = lib.licenses.mit;
              platforms = lib.platforms.linux ++ lib.platforms.darwin;
            };
          }
        );
    in
    {
      _module.args.workspace = {
        inherit
          craneLib
          native
          nativeDeps
          components
          names
          wasmEnv
          ;
        toolchain = toolchain pkgs;
      };

      packages = rec {
        inherit components;
        locket = binary "locket" components;
        kernel = binary "locket-kernel" pkgs.emptyDirectory;
        default = locket;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # `bin/Locket`, its one file built by `launcher-nixpkgs`'s rustc alone, so neither its
        # store path nor its bytes change with the locket's nixpkgs or with locket.
        launcher =
          let
            launcherPkgs = inputs.launcher-nixpkgs.legacyPackages.${system};
          in
          launcherPkgs.runCommandCC "locket-launcher"
            {
              nativeBuildInputs = [ launcherPkgs.rustc ];
              meta.mainProgram = "Locket";
            }
            ''
              mkdir -p $out/bin
              rustc --edition 2024 -C opt-level=2 -C strip=symbols -o $out/bin/Locket \
                ${../bin/launcher/main.rs}
            '';
      };
    };
}
