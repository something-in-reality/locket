# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names:
#
# - `default`: locket, the one package a machine installs: `bin/locket`, the command, with its
#   bash, fish and zsh completions; `bin/locketd`, a host's kernel; and the release,
#   `share/locket/release/<name>/`, each crate under components/ built for wasm32-wasip3 as
#   `component.wasm` beside its `world.wit`, `deps/` and `component.toml`, which both binaries
#   name at compile time as `LOCKET_COMPONENTS`. Its version is the workspace's, with the
#   revision of the flake it is built from as build metadata where the flake states one.
# - `iroh-relay`: iroh's relay server, the version the workspace's `iroh` speaks.
# - `launcher`, on a Mac: the program launchd runs as the daemons `locket` and `locket-activate`.
#
# `workspace`, a module argument of each system, holds what dev.nix builds with.
{ inputs, self, ... }:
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

      inherit ((lib.importTOML ../Cargo.toml).workspace.package) version;
      revision = self.shortRev or self.dirtyShortRev or null;

      # The components of the release: each directory under components/.
      components = lib.attrNames (
        lib.filterAttrs (_: type: type == "directory") (builtins.readDir ../components)
      );

      # The workspace's Cargo sources, its WIT with each link of a package's `deps/`, each
      # `component.toml`, and the lock files the crates include; less the proofs and the launcher,
      # which are no members.
      src = lib.fileset.toSource {
        root = ../.;
        fileset =
          lib.fileset.difference
            (lib.fileset.unions [
              (craneLib.fileset.commonCargoSources ../.)
              (lib.fileset.fileFilter (
                file:
                file.hasExt "wit" || file.hasExt "lock" || file.name == "component.toml" || file.type == "symlink"
              ) ../.)
            ])
            (
              lib.fileset.unions [
                (lib.fileset.maybeMissing ../proofs)
                ../bin/launcher
              ]
            );
      };

      # The registry's crates as Cargo.lock names them.
      vendor = craneLib.vendorCargoDeps { inherit src; };

      # wasi-libc's headers for wasm32-wasip3, which aws-lc-rs's C compiles against: nixpkgs'
      # wasilibc source laid out by its own CMake with the unwrapped clang of rustc's LLVM. The
      # objects link against the libc.a rustc ships for the target.
      wasiSysroot =
        let
          llvm = pkgs.llvmPackages_23;
        in
        pkgs.stdenvNoCC.mkDerivation {
          pname = "wasi-sysroot-wasm32-wasip3";
          inherit (pkgs.wasilibc) version src;
          nativeBuildInputs = [
            pkgs.cmake
            pkgs.ninja
            pkgs.wasm-tools
          ];
          dontUseCmakeConfigure = true;
          buildPhase = ''
            runHook preBuild
            cmake -S . -B build -G Ninja \
              -DCMAKE_C_COMPILER=${llvm.clang-unwrapped}/bin/clang \
              -DCMAKE_AR=${llvm.llvm}/bin/llvm-ar \
              -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
              -DTARGET_TRIPLE=wasm32-wasip3 \
              -DUSE_WASM_COMPONENT_LD=OFF \
              -DBINDINGS_TARGET=OFF \
              -DBUILTINS_LIB=/dev/null
            ninja -C build sysroot_inc
            runHook postBuild
          '';
          installPhase = ''
            mkdir -p $out
            cp -r build/sysroot/include $out/include
          '';
        };

      # The C compiler, archiver and sysroot of the crates that compile C for wasm32-wasip3:
      # aws-lc-rs's. Each source path under the toolchain or the vendored crates is written as one
      # outside the store, so a panic's location names no store path and a component is the same
      # bytes on every platform.
      wasmEnv =
        let
          llvm = pkgs.llvmPackages_23;
        in
        {
          CC_wasm32_wasip3 = "${llvm.clang-unwrapped}/bin/clang";
          AR_wasm32_wasip3 = "${llvm.llvm}/bin/llvm-ar";
          CFLAGS_wasm32_wasip3 = "--sysroot=${wasiSysroot}";
          CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS = lib.concatStringsSep " " [
            "-C target-feature=+simd128"
            "--remap-path-prefix=${toolchain pkgs}=/rust"
            "--remap-path-prefix=${vendor}=/cargo"
          ];
        };

      # What the native crates name at compile time: the OpenSSH `ssh` runs.
      nativeEnv = {
        LOCKET_OPENSSH = "${pkgs.opensshPackages.openssh}";
      };

      # The dummy source of a dependency-only build: crane's, with a target for the crate `tests`,
      # whose only targets crane's leaves out, and the shim `wasi` as its source states it.
      dummy = {
        extraDummyScript = ''
          mkdir -p $out/tests/tests
          echo 'fn main() {}' > $out/tests/tests/dummy.rs
          cp -f ${src}/shim/wasi/src/lib.rs $out/shim/wasi/src/lib.rs
        '';
      };

      common = {
        inherit src version;
        strictDeps = true;
        cargoVendorDir = vendor;
        doCheck = false;
      };

      # The release build of the components, each package version-qualified, as `log` alone is
      # also a crate of the registry.
      wasm = common // {
        pname = "locket-release";
        env = wasmEnv;
        buildPhaseCargoCommand = "cargoWithProfile build --locked --target wasm32-wasip3 ${
          lib.concatMapStringsSep " " (name: "-p ${name}@${version}") components
        }";
        doInstallCargoArtifacts = false;
      };

      # The release: each component as `<name>/component.wasm` beside its `world.wit`, `deps/`
      # and `component.toml`.
      release = craneLib.mkCargoDerivation (
        wasm
        // {
          cargoArtifacts = craneLib.buildDepsOnly (wasm // dummy);
          # A host's system holds the release, and nothing that compiled it.
          disallowedReferences = [
            (toolchain pkgs)
            vendor
          ];
          installPhaseCommand = lib.concatMapStrings (name: ''
            install -D -m 0444 target/wasm32-wasip3/release/${lib.replaceStrings [ "-" ] [ "_" ] name}.wasm \
              $out/${name}/component.wasm
            install -m 0444 components/${name}/world.wit components/${name}/component.toml $out/${name}/
            if [ -d components/${name}/deps ]; then
              cp -rL components/${name}/deps $out/${name}/deps
              chmod -R a-w $out/${name}/deps
            fi
          '') components;
        }
      );

      native = common // {
        pname = "locket";
        cargoExtraArgs = "--locked -p locket-cli -p kernel";
      };

      locket = craneLib.buildPackage (
        native
        // {
          cargoArtifacts = craneLib.buildDepsOnly (native // dummy // { env = nativeEnv; });
          env = nativeEnv // {
            LOCKET_COMPONENTS = "${placeholder "out"}/share/locket/release";
            LOCKET_VERSION = if revision == null then version else "${version}+${revision}";
            # The flake the package is built from, whose `packages.<system>.image` a deploy
            # realises where it makes a machine.
            LOCKET_FLAKE = "path:${self}";
          };
          nativeBuildInputs = [ pkgs.installShellFiles ];
          postInstall = ''
            mkdir -p $out/share/locket
            cp -r --no-preserve=mode ${release} $out/share/locket/release
          ''
          + lib.optionalString (pkgs.stdenv.buildPlatform.canExecute pkgs.stdenv.hostPlatform) ''
            installShellCompletion --cmd locket \
              --bash <(COMPLETE=bash $out/bin/locket) \
              --fish <(COMPLETE=fish $out/bin/locket) \
              --zsh <(COMPLETE=zsh $out/bin/locket)
          '';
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
        inherit wasmEnv nativeEnv;
        toolchain = toolchain pkgs;
      };

      packages = {
        default = locket;
        # iroh's relay server, from its crate and the lock file it publishes.
        iroh-relay = pkgs.rustPlatform.buildRustPackage rec {
          pname = "iroh-relay";
          version = "1.6.0";
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-F7RMXJTjBQJBQeKpeFeREMrLqcyn9J22I9z5HxNWrQE=";
          };
          cargoHash = "sha256-QpXglixaL+gJ1D9sQhnEEtnBY2W12DaD6fUXpiPxTGk=";
          buildFeatures = [ "server" ];
          cargoBuildFlags = [
            "--bin"
            "iroh-relay"
          ];
          doCheck = false;
          meta.mainProgram = "iroh-relay";
        };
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
